use std::num::NonZeroU32;

use bevy::{
    app::{App, PostUpdate},
    asset::{Assets, Handle, RenderAssetUsages, UntypedAssetId, VisitAssetDependencies},
    camera::{
        primitives::{Aabb, MeshAabb},
        visibility::Visibility,
    },
    ecs::{
        change_detection::{DetectChanges, Ref},
        component::Component,
        entity::Entity,
        hierarchy::{ChildOf, Children},
        query::With,
        reflect::ReflectComponent,
        schedule::IntoScheduleConfigs,
        system::{Commands, Query, Res},
    },
    image::Image,
    light::FogVolume,
    math::{IVec3, Vec3},
    mesh::{Mesh, Mesh3d},
    pbr::{MeshMaterial3d, StandardMaterial},
    platform::collections::{HashMap, HashSet},
    reflect::Reflect,
    transform::{TransformSystems, components::Transform},
};
#[cfg(feature = "generate_voxels")]
use bevy::{ecs::world::World, world_serialization::WorldAsset};
use vox_bake::{BakedMeshAtlas, BakedPalette, VoxelTextureMode, bake_model_chunk};

use super::{
    RawVoxel, Voxel, VoxelModel, VoxelModelAssets,
    modify::{ModifyVoxelError, VoxelRegionMode},
};
use crate::VoxelPalette;
use crate::{VoxelCloudSource, VoxelModelSource};

type ChunkKey = [u32; 3];

#[derive(Component, Clone, Reflect)]
#[reflect(Component)]
pub(crate) struct EditableChunkRoot;

#[derive(Component)]
struct ChunkMesh(ChunkKey);

#[derive(Component)]
struct PublishedChunkRevision(u64);

#[derive(Component)]
struct ChunkCloud;

#[derive(Clone, Debug)]
struct Chunk {
    mesh: Handle<Mesh>,
    transmissive: bool,
    material: Handle<StandardMaterial>,
    translation: Vec3,
    bounds: Aabb,
}

#[derive(Clone, Debug)]
pub(super) struct EditableChunks {
    edge: NonZeroU32,
    usage: RenderAssetUsages,
    material: Option<Handle<StandardMaterial>>,
    transmission_material: Option<Handle<StandardMaterial>>,
    cloud: Option<Handle<Image>>,
    optics: OpticalCounts,
    surfaces: HashMap<ChunkKey, Chunk>,
    revision: u64,
}

impl VisitAssetDependencies for EditableChunks {
    fn visit_dependencies(&self, visit: &mut impl FnMut(UntypedAssetId)) {
        self.material.visit_dependencies(visit);
        self.transmission_material.visit_dependencies(visit);
        self.cloud.visit_dependencies(visit);
        for chunk in self.surfaces.values() {
            chunk.mesh.visit_dependencies(visit);
            chunk.material.visit_dependencies(visit);
        }
    }
}

pub(crate) trait ChunkAssets {
    fn mesh(&mut self, mesh: Mesh) -> Handle<Mesh>;
    fn material(&mut self, material: StandardMaterial) -> Handle<StandardMaterial>;
    fn image(&mut self, image: Image) -> Handle<Image>;
}

struct RuntimeChunkAssets<'a> {
    meshes: &'a mut Assets<Mesh>,
    materials: &'a mut Assets<StandardMaterial>,
    images: &'a mut Assets<Image>,
}

impl ChunkAssets for RuntimeChunkAssets<'_> {
    fn mesh(&mut self, mesh: Mesh) -> Handle<Mesh> {
        self.meshes.add(mesh)
    }
    fn material(&mut self, material: StandardMaterial) -> Handle<StandardMaterial> {
        self.materials.add(material)
    }
    fn image(&mut self, image: Image) -> Handle<Image> {
        self.images.add(image)
    }
}

#[derive(Clone, Debug, Default)]
struct OpticalCounts {
    refraction_sum: f64,
    refraction_count: usize,
    cloud_count: usize,
}

impl OpticalCounts {
    fn add(&mut self, ior: Option<f32>, density: f32) {
        if let Some(ior) = ior {
            self.refraction_count += 1;
            self.refraction_sum += f64::from(ior);
        }
        self.cloud_count += usize::from(density > 0.0);
    }

    fn remove(&mut self, ior: Option<f32>, density: f32) {
        if let Some(ior) = ior {
            self.refraction_count -= 1;
            self.refraction_sum -= f64::from(ior);
            if self.refraction_count == 0 {
                self.refraction_sum = 0.0;
            }
        }
        self.cloud_count -= usize::from(density > 0.0);
    }

    fn average_ior(&self) -> Option<f32> {
        (self.refraction_count != 0)
            .then(|| (self.refraction_sum / self.refraction_count as f64) as f32)
    }
}

fn optical_values(palette: &BakedPalette, voxel: RawVoxel) -> (Option<f32>, f32) {
    if voxel == RawVoxel::EMPTY {
        return (None, 0.0);
    }
    let index = voxel.0 as usize;
    let ior = palette.indices_of_refraction[index];
    let density = if ior.is_some() {
        0.0
    } else {
        palette.density_for_voxel[index].unwrap_or(0.0)
    };
    (ior, density)
}

fn cloud_image(dimensions: [u32; 3], densities: Vec<f32>) -> Image {
    super::cloud::create_cloud_image(&vox_bake::BakedVolume {
        dimensions,
        densities,
    })
}

pub(crate) fn install(app: &mut App) {
    app.register_type::<EditableChunkRoot>().add_systems(
        PostUpdate,
        // Consume queued asset events before propagating newly spawned children.
        // UI text publishes asset events after layout, which itself requires
        // transform propagation. Ordering after asset events here creates a cycle.
        sync_chunk_children.before(TransformSystems::Propagate),
    );
}

#[cfg(feature = "generate_voxels")]
impl super::VoxelSceneAssets<'_, '_> {
    /// Create an editable scene with independently remeshed chunks.
    ///
    /// Supports greedy and beveled meshing with palette and packed textures, including
    /// packed ambient occlusion, transmissive surfaces, and clouds.
    /// The voxel grid is retained, and Bevy publishes chunk children in PostUpdate.
    pub fn create_editable_chunked_scene(
        &mut self,
        model: VoxelModel,
        palette_handle: Handle<VoxelPalette>,
        chunk_size: NonZeroU32,
        retain_mesh_data: bool,
    ) -> Result<Handle<WorldAsset>, super::CreateVoxelSceneError> {
        self.create_editable_chunked_scene_with_settings(
            model,
            palette_handle,
            super::VoxelSceneSettings {
                chunk_size: Some(chunk_size),
                retain_mesh_data,
                ..Default::default()
            },
        )
    }

    /// Create editable chunks with the mesh retention and Solari options from
    /// `settings`. Voxel data is always retained. Set `settings.chunk_size` to
    /// the desired chunk edge length.
    pub fn create_editable_chunked_scene_with_settings(
        &mut self,
        mut model: VoxelModel,
        palette_handle: Handle<VoxelPalette>,
        settings: super::VoxelSceneSettings,
    ) -> Result<Handle<WorldAsset>, super::CreateVoxelSceneError> {
        let chunk_size = settings
            .chunk_size
            .ok_or(super::CreateVoxelSceneError::MissingEditableChunkSize)?;
        settings.prepare_models(std::slice::from_mut(&mut model))?;
        let assets = &mut self.model_assets;
        let palette = assets
            .palettes
            .get(&palette_handle)
            .ok_or(super::CreateVoxelSceneError::PaletteUnavailable)?;
        let usage = settings.mesh_asset_usage();
        model.prepare_editable_chunks(
            palette,
            chunk_size,
            usage,
            &mut RuntimeChunkAssets {
                meshes: &mut assets.meshes,
                materials: &mut assets.materials,
                images: &mut assets.images,
            },
        )?;

        let mut world = World::new();
        world.spawn((
            crate::VoxelModelInstance,
            Visibility::Visible,
            EditableChunkRoot,
            VoxelModelSource(assets.models.add(model)),
            crate::VoxelPaletteSource(palette_handle),
        ));
        Ok(self.scenes.add(WorldAsset::new(world)))
    }
}

impl VoxelModel {
    pub(crate) fn prepare_editable_chunks(
        &mut self,
        palette: &VoxelPalette,
        chunk_size: NonZeroU32,
        usage: RenderAssetUsages,
        assets: &mut impl ChunkAssets,
    ) -> Result<(), vox_bake::BakeError> {
        let has_transmission = palette
            .baked
            .indices_of_refraction
            .iter()
            .any(Option::is_some);
        let has_cloud = palette.baked.density_for_voxel.iter().any(Option::is_some);
        let mut optics = OpticalCounts::default();
        if has_transmission || has_cloud {
            for &voxel in &self.grid.voxels {
                let (ior, density) = optical_values(&palette.baked, voxel);
                optics.add(ior, density);
            }
        }
        let cloud = (optics.cloud_count != 0).then(|| {
            let [nx, ny, nz] = self.grid.model_dimensions;
            let pad = self.grid.padding / 2;
            let mut densities = Vec::with_capacity(self.grid.voxels.len());
            for z in 0..nz {
                for y in 0..ny {
                    let offset = self.grid.linearize([pad, y + pad, z + pad]);
                    densities.extend(
                        self.grid.voxels[offset..offset + nx as usize]
                            .iter()
                            .map(|&voxel| optical_values(&palette.baked, voxel).1),
                    );
                }
            }
            assets.image(cloud_image(self.grid.model_dimensions, densities))
        });
        let (material, transmission_material) =
            if self.bake_settings.texture_mode == VoxelTextureMode::Palette {
                let mut material =
                    palette.create_editable_palette_material(|_, image| assets.image(image));
                let transmission_material = has_transmission.then(|| {
                    let mut transmissive = material.clone();
                    let ior = optics.average_ior().unwrap_or(transmissive.ior);
                    super::configure_material(&mut transmissive, Some(ior), self);
                    assets.material(transmissive)
                });
                super::configure_material(&mut material, None, self);
                (Some(assets.material(material)), transmission_material)
            } else {
                (None, None)
            };
        let mut chunks = EditableChunks {
            edge: chunk_size,
            usage,
            material,
            transmission_material,
            cloud,
            optics,
            surfaces: HashMap::default(),
            revision: 0,
        };
        let [nx, ny, nz] = self
            .grid
            .model_dimensions
            .map(|axis| axis.div_ceil(chunk_size.get()));
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let key = [x, y, z];
                    let surface = bake_model_chunk(
                        &self.grid,
                        &palette.baked,
                        &self.bake_settings,
                        chunk_size,
                        key,
                    )?;
                    if let Some((translation, atlas)) = surface {
                        let chunk = chunks.create_chunk(self, palette, translation, atlas, assets);
                        chunks.surfaces.insert(key, chunk);
                    }
                }
            }
        }
        self.editable_chunks = Some(chunks);
        Ok(())
    }
}

impl EditableChunks {
    fn create_chunk(
        &self,
        model: &VoxelModel,
        palette: &VoxelPalette,
        translation: [f32; 3],
        atlas: BakedMeshAtlas,
        assets: &mut impl ChunkAssets,
    ) -> Chunk {
        let transmissive = atlas
            .used_palette_indices
            .iter()
            .any(|&index| palette.baked.indices_of_refraction[index as usize].is_some());
        let material = match (&self.material, &self.transmission_material) {
            (_, Some(material)) if transmissive => material.clone(),
            (Some(material), _) => material.clone(),
            (None, _) => {
                let mut material =
                    palette.create_atlas_material(&atlas, |_, image| assets.image(image));
                super::configure_material(
                    &mut material,
                    self.optics.average_ior().filter(|_| transmissive),
                    model,
                );
                assets.material(material)
            }
        };
        let mesh = super::mesh::to_bevy_mesh(atlas.mesh, self.usage, model.solari);
        Chunk {
            bounds: mesh.get_aabb().expect("surface has positions"),
            mesh: assets.mesh(mesh),
            transmissive,
            material,
            translation: translation.into(),
        }
    }
}

impl VoxelModelAssets<'_, '_> {
    pub(super) fn modify_editable_chunks(
        &mut self,
        model_handle: Handle<VoxelModel>,
        palette_handle: Handle<VoxelPalette>,
        region: VoxelRegionMode,
        modify: impl Fn(IVec3, &Voxel, &VoxelModel) -> Voxel,
    ) -> Result<(), ModifyVoxelError> {
        let palette = self
            .palettes
            .get(&palette_handle)
            .ok_or(ModifyVoxelError::PaletteUnavailable)?;
        let mut model = self
            .models
            .get_mut(&model_handle)
            .ok_or(ModifyVoxelError::ModelUnavailable)?;
        let chunks = model
            .editable_chunks
            .as_ref()
            .ok_or(ModifyVoxelError::ModelUnavailable)?;
        if chunks
            .material
            .as_ref()
            .is_some_and(|material| !self.materials.contains(material))
            || chunks
                .transmission_material
                .as_ref()
                .is_some_and(|material| !self.materials.contains(material))
        {
            return Err(ModifyVoxelError::MaterialUnavailable);
        }
        if chunks
            .cloud
            .as_ref()
            .is_some_and(|image| !self.images.contains(image))
        {
            return Err(ModifyVoxelError::CloudImageUnavailable);
        }
        let edge = chunks.edge.get();
        let size = model.grid.model_dimensions;
        if size.contains(&0) {
            return Ok(());
        }
        let region = region.clamped(model.size());
        let end = region.origin + region.size;
        let padding = model.padding() / 2;
        let mut patch = Vec::new();
        let mut dirty = HashSet::default();
        let mut density_patch = Vec::new();
        let mut optics = chunks.optics.clone();
        let ao = model.bake_settings.texture_mode.baked_ambient_occlusion();
        let bevel = u32::from(
            model.bake_settings.mesher == vox_bake::VoxelMesher::Beveled && model.padding() >= 2,
        );
        for z in region.origin.z..end.z {
            for y in region.origin.y..end.y {
                for x in region.origin.x..end.x {
                    let point = IVec3::new(x, y, z);
                    let xyz = point.as_uvec3().to_array();
                    let index = model.grid.linearize(xyz.map(|axis| axis + padding));
                    let old = model.grid.voxels[index];
                    let new = RawVoxel::from(modify(point, &old.into(), &model));
                    if old != new {
                        let (old_ior, old_density) = optical_values(&palette.baked, old);
                        let (new_ior, new_density) = optical_values(&palette.baked, new);
                        if old_ior != new_ior || old_density != new_density {
                            optics.remove(old_ior, old_density);
                            optics.add(new_ior, new_density);
                        }
                        if old_density != new_density {
                            density_patch.push((vox_bake::linearize(xyz, size), new_density));
                        }
                        patch.push((index, old, new));
                        let old_occupied = old != RawVoxel::EMPTY && old_density == 0.0;
                        let new_occupied = new != RawVoxel::EMPTY && new_density == 0.0;
                        if let Some(ao) = ao
                            && old_occupied != new_occupied
                        {
                            invalidate_nearby_chunks(
                                xyz,
                                size,
                                edge,
                                ao.depth as u32 + bevel,
                                &mut dirty,
                            );
                        } else if bevel != 0 && (old_occupied || new_occupied) {
                            invalidate_nearby_chunks(xyz, size, edge, bevel, &mut dirty);
                        } else if old_occupied || new_occupied {
                            invalidate_chunks(xyz, size, edge, &mut dirty);
                        }
                    }
                }
            }
        }
        if patch.is_empty() {
            return Ok(());
        }
        // Stage every atlas before touching the render assets or publishing a model change.
        let grid = &mut model.bypass_change_detection().grid;
        for &(index, _, voxel) in &patch {
            grid.voxels[index] = voxel;
        }
        let edge = model.editable_chunks.as_ref().unwrap().edge;
        let baked = dirty
            .into_iter()
            .map(|key| {
                bake_model_chunk(&model.grid, &palette.baked, &model.bake_settings, edge, key)
                    .map(|surface| (key, surface))
            })
            .collect::<Result<Vec<_>, _>>();
        let baked = match baked {
            Ok(baked) => baked,
            Err(error) => {
                let grid = &mut model.bypass_change_detection().grid;
                for (index, voxel, _) in patch {
                    grid.voxels[index] = voxel;
                }
                return Err(error.into());
            }
        };
        let mut chunks = model.editable_chunks.take().unwrap();
        if chunks.optics.average_ior() != optics.average_ior()
            && let Some(ior) = optics.average_ior()
        {
            if let Some(handle) = &chunks.transmission_material {
                self.materials.get_mut(handle).unwrap().ior = ior;
            } else if chunks.material.is_none() {
                for chunk in chunks.surfaces.values().filter(|chunk| chunk.transmissive) {
                    if let Some(mut material) = self.materials.get_mut(&chunk.material) {
                        material.ior = ior;
                    }
                }
            }
        }
        if optics.cloud_count == 0 {
            chunks.cloud = None;
        } else if !density_patch.is_empty() {
            if chunks.cloud.is_none() {
                let densities = vec![0.0; size.into_iter().map(|axis| axis as usize).product()];
                chunks.cloud = Some(self.images.add(cloud_image(size, densities)));
            }
            let mut image = self.images.get_mut(chunks.cloud.as_ref().unwrap()).unwrap();
            let data = image
                .data
                .as_mut()
                .expect("editable cloud density is retained on the CPU");
            for (index, density) in density_patch {
                data[index * 4..index * 4 + 4].copy_from_slice(&density.to_le_bytes());
            }
        }
        chunks.optics = optics;
        for (key, surface) in baked {
            if let Some((translation, atlas)) = surface {
                let chunk = chunks.create_chunk(
                    &model,
                    palette,
                    translation,
                    atlas,
                    &mut RuntimeChunkAssets {
                        meshes: &mut self.meshes,
                        materials: &mut self.materials,
                        images: &mut self.images,
                    },
                );
                chunks.surfaces.insert(key, chunk);
            } else {
                chunks.surfaces.remove(&key);
            }
        }
        chunks.revision = chunks.revision.wrapping_add(1);
        model.editable_chunks = Some(chunks);
        Ok(())
    }
}

fn invalidate_chunks(xyz: [u32; 3], size: [u32; 3], edge: u32, dirty: &mut HashSet<ChunkKey>) {
    let key = xyz.map(|axis| axis / edge);
    dirty.insert(key);
    for axis in 0..3 {
        let coordinate = xyz[axis];
        if coordinate > 0 && coordinate.is_multiple_of(edge) {
            let mut neighbor = key;
            neighbor[axis] -= 1;
            dirty.insert(neighbor);
        }
        if coordinate + 1 < size[axis] && (coordinate + 1).is_multiple_of(edge) {
            let mut neighbor = key;
            neighbor[axis] += 1;
            dirty.insert(neighbor);
        }
    }
}

fn invalidate_nearby_chunks(
    point: [u32; 3],
    size: [u32; 3],
    edge: u32,
    depth: u32,
    dirty: &mut HashSet<ChunkKey>,
) {
    // Bevel contours and AO samples can cross diagonal seams.
    let min = point.map(|axis| axis.saturating_sub(depth) / edge);
    let max: [u32; 3] =
        std::array::from_fn(|axis| point[axis].saturating_add(depth).min(size[axis] - 1) / edge);
    for z in min[2]..=max[2] {
        for y in min[1]..=max[1] {
            for x in min[0]..=max[0] {
                dirty.insert([x, y, z]);
            }
        }
    }
}

fn sync_chunk_children(
    mut commands: Commands,
    roots: Query<
        (
            Entity,
            Ref<VoxelModelSource>,
            Option<&Children>,
            Option<&VoxelCloudSource>,
            Option<&PublishedChunkRevision>,
        ),
        With<EditableChunkRoot>,
    >,
    clouds: Query<(), With<ChunkCloud>>,
    children: Query<(&ChunkMesh, &Mesh3d)>,
    models: Res<Assets<VoxelModel>>,
) {
    for (root, source, descendants, current_cloud, published) in &roots {
        let Some(model) = models.get(&source.0) else {
            continue;
        };
        let Some(chunks) = &model.editable_chunks else {
            continue;
        };
        if !source.is_changed() && published.is_some_and(|revision| revision.0 == chunks.revision) {
            continue;
        }
        commands
            .entity(root)
            .insert(PublishedChunkRevision(chunks.revision));
        if current_cloud.map(|cloud| &cloud.0) != chunks.cloud.as_ref() {
            for child in descendants.into_iter().flatten() {
                if clouds.contains(*child) {
                    commands.entity(*child).despawn();
                }
            }
            if let Some(image) = &chunks.cloud {
                commands
                    .entity(root)
                    .insert(VoxelCloudSource(image.clone()));
                commands.spawn((
                    ChildOf(root),
                    ChunkCloud,
                    FogVolume {
                        density_texture: Some(image.clone()),
                        absorption: 0.1,
                        ..Default::default()
                    },
                    Transform::from_scale(model.model_size()),
                ));
            } else {
                commands.entity(root).remove::<VoxelCloudSource>();
            }
        }
        let mut present = HashSet::<ChunkKey>::default();
        for child in descendants.into_iter().flatten() {
            let Ok((key, mesh)) = children.get(*child) else {
                continue;
            };
            if let Some(chunk) = chunks.surfaces.get(&key.0) {
                present.insert(key.0);
                if mesh.0 != chunk.mesh {
                    commands.entity(*child).insert((
                        Mesh3d(chunk.mesh.clone()),
                        MeshMaterial3d(chunk.material.clone()),
                        chunk.bounds,
                    ));
                }
            } else {
                commands.entity(*child).despawn();
            }
        }
        for (&key, chunk) in &chunks.surfaces {
            if !present.contains(&key) {
                #[allow(unused_mut, unused_variables)]
                let mut child = commands.spawn((
                    ChildOf(root),
                    ChunkMesh(key),
                    Mesh3d(chunk.mesh.clone()),
                    MeshMaterial3d(chunk.material.clone()),
                    Transform::from_translation(chunk.translation),
                    Visibility::Inherited,
                    chunk.bounds,
                ));
                #[cfg(feature = "solari")]
                if model.solari {
                    child.insert(super::mesh::SolariVoxelMesh);
                }
            }
        }
    }
}

#[cfg(all(test, feature = "generate_voxels"))]
mod tests {
    use super::*;
    use bevy::{ecs::system::SystemState, math::UVec3, world_serialization::WorldAssetRoot};

    #[test]
    fn editing_an_occluder_updates_beveled_chunks() {
        check_occluder_edit(vox_bake::VoxelMesher::Beveled);
    }

    #[test]
    fn editing_an_occluder_rebakes_ao_across_an_empty_chunk() {
        check_occluder_edit(vox_bake::VoxelMesher::Greedy);
    }

    fn check_occluder_edit(mesher: vox_bake::VoxelMesher) {
        let mut app = App::new();
        crate::test_support::setup_app(&mut app);
        let world = app.world_mut();
        let mut scenes = SystemState::<crate::VoxelSceneAssets>::new(world);
        let mut assets = scenes.get_mut(world).unwrap();
        let palette = assets.add_palette(VoxelPalette::new(
            vec![crate::VoxelElement::default()],
            true,
        ));
        let mut model = VoxelModel::new(
            UVec3::new(8, 4, 4),
            crate::VoxBakeSettings {
                mesher,
                texture_mode: VoxelTextureMode::Packed(crate::TexturePackSettings {
                    ambient_occlusion: Some(crate::AmbientOcclusionSettings {
                        depth: 3,
                        intensity: 1.0,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        model.set_voxel(IVec3::new(1, 1, 1), Voxel(1)).unwrap();
        let scene = assets
            .create_editable_chunked_scene(model, palette, NonZeroU32::new(2).unwrap(), true)
            .unwrap();
        let scene = world.spawn(WorldAssetRoot(scene)).id();
        app.update();

        let world = app.world_mut();
        let root = world.get::<Children>(scene).unwrap()[0];
        let initial_chunk = world.get::<Children>(root).unwrap()[0];
        let mut edit = SystemState::<VoxelModelAssets>::new(world);
        let ao_pixels = |app: &App| {
            let world = app.world();
            let handle = &world
                .get::<MeshMaterial3d<StandardMaterial>>(initial_chunk)
                .unwrap()
                .0;
            let image = world
                .resource::<Assets<StandardMaterial>>()
                .get(handle)
                .unwrap()
                .occlusion_texture
                .as_ref()
                .unwrap();
            world
                .resource::<Assets<Image>>()
                .get(image)
                .unwrap()
                .data
                .clone()
                .unwrap()
        };
        let before = ao_pixels(&app);
        let region = || {
            VoxelRegionMode::Box(crate::VoxelRegion {
                origin: IVec3::new(4, 1, 1),
                size: IVec3::ONE,
            })
        };
        edit.get_mut(app.world_mut())
            .unwrap()
            .modify(root, region(), |_, _, _| Voxel(1))
            .unwrap();
        app.update();
        let occluded = ao_pixels(&app);
        assert!(
            occluded
                .iter()
                .zip(&before)
                .any(|(after, before)| after < before)
        );
        edit.get_mut(app.world_mut())
            .unwrap()
            .modify(root, region(), |_, _, _| Voxel::EMPTY)
            .unwrap();
        app.update();
        assert_eq!(ao_pixels(&app), before);
    }

    #[test]
    fn packed_edits_replace_local_atlases_and_roll_back_on_packing_failure() {
        let mut app = App::new();
        crate::test_support::setup_app(&mut app);
        let world = app.world_mut();
        let mut state = SystemState::<crate::VoxelSceneAssets>::new(world);
        let mut assets = state.get_mut(world).unwrap();
        let palette = assets.add_palette(VoxelPalette::from_colors(
            vec![
                bevy::color::palettes::css::RED.into(),
                bevy::color::palettes::css::GREEN.into(),
            ],
            true,
        ));
        let settings = crate::VoxBakeSettings {
            texture_mode: VoxelTextureMode::Packed(Default::default()),
            ..Default::default()
        };
        let solid = crate::SDF::cuboid(Vec3::splat(4.0)).voxelize(
            UVec3::new(4, 1, 1),
            settings.clone(),
            Voxel(1),
        );
        let edge = NonZeroU32::new(2).unwrap();
        let canvas = assets
            .create_editable_chunked_scene(solid, palette.clone(), edge, true)
            .unwrap();
        let empty = VoxelModel::new(
            UVec3::splat(2),
            crate::VoxBakeSettings {
                texture_mode: VoxelTextureMode::Packed(crate::TexturePackSettings {
                    max_dimension: 1,
                    padding: 0,
                    alignment: 1,
                    ..Default::default()
                }),
                ..settings
            },
        );
        let tiny_canvas = assets
            .create_editable_chunked_scene(empty, palette, edge, true)
            .unwrap();
        let canvas = world.spawn(WorldAssetRoot(canvas)).id();
        let tiny_canvas = world.spawn(WorldAssetRoot(tiny_canvas)).id();
        app.update();

        let world = app.world_mut();
        let canvas = world.get::<Children>(canvas).unwrap()[0];
        let tiny_canvas = world.get::<Children>(tiny_canvas).unwrap()[0];
        let model_handle = world.get::<VoxelModelSource>(canvas).unwrap().0.clone();
        let mut edit = SystemState::<VoxelModelAssets>::new(world);
        let region = || {
            VoxelRegionMode::Box(crate::VoxelRegion {
                origin: IVec3::ZERO,
                size: IVec3::ONE,
            })
        };
        let handles = |app: &App| {
            let models = app.world().resource::<Assets<VoxelModel>>();
            let surfaces = &models
                .get(&model_handle)
                .unwrap()
                .editable_chunks
                .as_ref()
                .unwrap()
                .surfaces;
            [[0, 0, 0], [1, 0, 0]]
                .map(|key| (surfaces[&key].mesh.id(), surfaces[&key].material.clone()))
        };
        let before = handles(&app);
        edit.get_mut(app.world_mut())
            .unwrap()
            .modify(canvas, region(), |_, _, _| Voxel(2))
            .unwrap();
        app.update();
        let after = handles(&app);
        assert_ne!(before[0], after[0]);
        assert_eq!(before[1], after[1]);
        let world = app.world();
        let material = world
            .resource::<Assets<StandardMaterial>>()
            .get(&after[0].1)
            .unwrap();
        let image = world
            .resource::<Assets<Image>>()
            .get(material.base_color_texture.as_ref().unwrap())
            .unwrap();
        assert!(image.width() > 1);

        let mut assets = edit.get_mut(app.world_mut()).unwrap();
        assert_eq!(
            assets.modify(tiny_canvas, region(), |_, _, _| Voxel(1)),
            Err(ModifyVoxelError::Bake(
                vox_bake::BakeError::MaterialAtlasTooLarge
            ))
        );
        assert_eq!(
            assets
                .get_model(tiny_canvas)
                .unwrap()
                .get_voxel_at_point(IVec3::ZERO),
            Ok(Voxel::EMPTY)
        );
        app.update();
        assert!(app.world().get::<Children>(tiny_canvas).is_none());
    }

    #[test]
    fn edits_switch_transmission_and_add_update_and_remove_clouds() {
        let mut app = App::new();
        crate::test_support::setup_app(&mut app);
        let world = app.world_mut();
        let mut scenes = SystemState::<crate::VoxelSceneAssets>::new(world);
        let mut assets = scenes.get_mut(world).unwrap();
        let palette = assets.add_palette(VoxelPalette::new(
            vec![
                crate::VoxelElement::default(),
                crate::VoxelElement {
                    translucency: 0.7,
                    refraction_index: 1.4,
                    ..Default::default()
                },
                crate::VoxelElement {
                    translucency: 0.5,
                    refraction_index: 1.6,
                    ..Default::default()
                },
                crate::VoxelElement {
                    density: 0.25,
                    ..Default::default()
                },
                crate::VoxelElement {
                    density: 0.5,
                    ..Default::default()
                },
            ],
            true,
        ));
        let model = crate::SDF::cuboid(Vec3::splat(4.0)).voxelize(
            UVec3::new(4, 1, 1),
            crate::VoxBakeSettings {
                texture_mode: crate::VoxelTextureMode::Palette,
                ..Default::default()
            },
            Voxel(1),
        );
        let scene = assets
            .create_editable_chunked_scene(model, palette, NonZeroU32::new(2).unwrap(), true)
            .unwrap();
        let scene = world.spawn(WorldAssetRoot(scene)).id();
        app.update();
        let world = app.world_mut();
        let root = world.get::<Children>(scene).unwrap()[0];
        let mut edit = SystemState::<VoxelModelAssets>::new(world);
        let edit_voxel = |app: &mut App, edit: &mut SystemState<VoxelModelAssets>, x, value| {
            edit.get_mut(app.world_mut())
                .unwrap()
                .modify(
                    root,
                    VoxelRegionMode::Box(crate::VoxelRegion {
                        origin: IVec3::new(x, 0, 0),
                        size: IVec3::ONE,
                    }),
                    |_, _, _| Voxel(value),
                )
                .unwrap();
            app.update();
        };
        let surface = |app: &App, key| {
            let world = app.world();
            let child = world
                .get::<Children>(root)
                .unwrap()
                .iter()
                .find(|&child| {
                    world
                        .get::<ChunkMesh>(*child)
                        .is_some_and(|chunk| chunk.0 == key)
                })
                .unwrap();
            (
                world.get::<Mesh3d>(*child).unwrap().id(),
                world
                    .get::<MeshMaterial3d<StandardMaterial>>(*child)
                    .unwrap()
                    .0
                    .clone(),
            )
        };
        let untouched = surface(&app, [1, 0, 0]);
        let opaque = surface(&app, [0, 0, 0]).1;
        assert!(app.world().get::<VoxelCloudSource>(root).is_none());
        edit_voxel(&mut app, &mut edit, 0, 2);
        assert_eq!(surface(&app, [1, 0, 0]), untouched);
        let glass = surface(&app, [0, 0, 0]).1;
        assert_ne!(glass, opaque);
        let material = |app: &App| {
            app.world()
                .resource::<Assets<StandardMaterial>>()
                .get(&glass)
                .unwrap()
                .ior
        };
        assert_eq!(material(&app), 1.4);
        edit_voxel(&mut app, &mut edit, 3, 3);
        assert_eq!(surface(&app, [1, 0, 0]).1, glass);
        assert!((material(&app) - 1.5).abs() < 0.0001);
        let other_mesh = surface(&app, [1, 0, 0]).0;

        edit_voxel(&mut app, &mut edit, 0, 4);
        assert_eq!(surface(&app, [0, 0, 0]).1, opaque);
        assert_eq!(surface(&app, [1, 0, 0]).0, other_mesh);
        assert_eq!(material(&app), 1.6);
        let cloud = app.world().get::<VoxelCloudSource>(root).unwrap().0.clone();
        assert!(
            app.world()
                .get::<Children>(root)
                .unwrap()
                .iter()
                .any(|child| {
                    app.world()
                        .get::<FogVolume>(*child)
                        .is_some_and(|volume| volume.density_texture.as_ref() == Some(&cloud))
                })
        );
        let density = |app: &App| {
            let images = app.world().resource::<Assets<Image>>();
            let data = images.get(&cloud).unwrap().data.as_ref().unwrap();
            f32::from_le_bytes(data[..4].try_into().unwrap())
        };
        assert_eq!(density(&app), 0.25);
        let cloud_neighbor_mesh = surface(&app, [0, 0, 0]).0;
        edit_voxel(&mut app, &mut edit, 0, 5);
        assert_eq!(surface(&app, [0, 0, 0]).0, cloud_neighbor_mesh);
        assert_eq!(app.world().get::<VoxelCloudSource>(root).unwrap().0, cloud);
        assert_eq!(density(&app), 0.5);
        edit_voxel(&mut app, &mut edit, 0, 1);
        assert!(app.world().get::<VoxelCloudSource>(root).is_none());
        assert!(
            app.world()
                .get::<Children>(root)
                .unwrap()
                .iter()
                .all(|child| app.world().get::<FogVolume>(*child).is_none())
        );
    }
}
