pub use self::voxel::Voxel;
#[cfg(feature = "generate_voxels")]
use crate::VoxelModelInstance;
use crate::model::mesh::MeshAtlas;
#[cfg(any(feature = "generate_voxels", feature = "modify_voxels"))]
use crate::{VoxelCloudSource, VoxelModelSource, VoxelPaletteSource};
#[cfg(any(feature = "generate_voxels", feature = "modify_voxels"))]
use bevy::{
    asset::Assets,
    ecs::{
        entity::Entity,
        query::QueryData,
        system::{Query, ResMut, SystemParam},
    },
    mesh::{Mesh, Mesh3d},
    pbr::MeshMaterial3d,
};
#[cfg(feature = "generate_voxels")]
use bevy::{
    asset::Handle,
    camera::{primitives::MeshAabb, visibility::Visibility},
    ecs::world::World,
    light::FogVolume,
    transform::components::Transform,
    world_serialization::WorldAsset,
};
use bevy::{
    asset::{Asset, RenderAssetUsages},
    ecs::component::Component,
    image::Image,
    math::{IVec3, UVec3},
    pbr::StandardMaterial,
    prelude::ReflectComponent,
    reflect::{Reflect, TypePath},
};
#[cfg(feature = "generate_voxels")]
use flipbook::{FlipbookFrame, FlipbookPlayer};
#[cfg(feature = "generate_voxels")]
use thiserror::Error;
use vox_bake::{BakeError, BakedModel, BakedPalette, VoxBakeSettings, VoxelGrid};
pub(crate) use voxel::RawVoxel;
#[cfg(feature = "modify_voxels")]
pub(super) mod editable_chunks;
pub(super) mod mesh;
#[cfg(feature = "modify_voxels")]
pub(super) mod modify;
pub(crate) mod queryable;
#[cfg(feature = "generate_voxels")]
pub(super) mod sdf;
pub use self::queryable::OutOfBoundsError;
mod palette;
pub use palette::{VoxelElement, VoxelPalette};
pub(super) mod cloud;
mod voxel;

/// A voxel grid and the settings used to bake it.
#[derive(Asset, TypePath, Clone, Debug)]
pub struct VoxelModel {
    pub(crate) grid: VoxelGrid,
    pub(crate) bake_settings: VoxBakeSettings,
    pub(crate) solari: bool,
    #[cfg(feature = "modify_voxels")]
    #[dependency]
    editable_chunks: Option<editable_chunks::EditableChunks>,
}

impl Default for VoxelModel {
    fn default() -> Self {
        Self::new(UVec3::ZERO, VoxBakeSettings::default())
    }
}

impl VoxelModel {
    /// Create a new, empty voxel model.
    pub fn new(size: UVec3, settings: VoxBakeSettings) -> Self {
        Self {
            grid: VoxelGrid::empty(size.into(), settings.mesh_outer_faces),
            bake_settings: settings,
            solari: false,
            #[cfg(feature = "modify_voxels")]
            editable_chunks: None,
        }
    }

    pub(crate) fn from_grid(grid: VoxelGrid, bake_settings: VoxBakeSettings) -> Self {
        Self {
            grid,
            bake_settings,
            solari: false,
            #[cfg(feature = "modify_voxels")]
            editable_chunks: None,
        }
    }

    pub(crate) fn _size(&self) -> IVec3 {
        let size: UVec3 = self.grid.model_dimensions.into();
        IVec3::try_from(size).unwrap_or(IVec3::ZERO)
    }

    pub(crate) fn padding(&self) -> u32 {
        self.grid.padding
    }

    pub(crate) fn bake(&self, palette: &BakedPalette) -> Result<BakedModel, BakeError> {
        vox_bake::bake_model(&self.grid, palette, &self.bake_settings)
    }

    pub(crate) fn remesh(
        &self,
        palette: &BakedPalette,
    ) -> Result<(Option<MeshAtlas>, Option<f32>, Option<Image>), BakeError> {
        let baked = self.bake(palette)?;
        let image = baked.volume.as_ref().map(cloud::create_cloud_image);
        Ok((baked.surface, baked.average_ior, image))
    }
}

#[cfg_attr(not(feature = "modify_voxels"), allow(dead_code))]
#[derive(Component, Reflect)]
#[reflect(Component)]
pub(crate) struct VoxelMeshAssetUsage(pub RenderAssetUsages);

#[cfg(any(feature = "generate_voxels", feature = "modify_voxels"))]
#[derive(QueryData)]
struct VoxelInstanceAssets {
    model: &'static VoxelModelSource,
    palette: &'static VoxelPaletteSource,
    mesh: Option<&'static Mesh3d>,
    material: Option<&'static MeshMaterial3d<StandardMaterial>>,
    cloud: Option<&'static VoxelCloudSource>,
    mesh_asset_usage: Option<&'static VoxelMeshAssetUsage>,
    static_chunks: Option<&'static crate::StaticVoxelChunks>,
    #[cfg(feature = "modify_voxels")]
    editable_chunks: Option<&'static editable_chunks::EditableChunkRoot>,
}

/// An error encountered while creating a generated voxel scene or animation.
#[cfg(feature = "generate_voxels")]
#[derive(Error, Debug)]
pub enum CreateVoxelSceneError {
    /// The supplied palette handle is not available.
    #[error("voxel palette asset is unavailable")]
    PaletteUnavailable,
    /// The animation contained no frames.
    #[error("voxel animation requires at least one frame")]
    EmptyAnimation,
    /// Editable chunks require an explicit edge length in the scene settings.
    #[cfg(feature = "modify_voxels")]
    #[error("editable voxel chunks require VoxelSceneSettings::chunk_size")]
    MissingEditableChunkSize,
    /// Reserved for mesher configurations that cannot be used with editable chunks.
    #[cfg(feature = "modify_voxels")]
    #[error("this mesher configuration does not support editable chunks")]
    UnsupportedEditableChunks,
    /// Solari was requested without the corresponding Cargo feature.
    #[error("VoxelSceneSettings::solari requires the solari Cargo feature")]
    SolariFeatureRequired,
    /// Baking a voxel model failed.
    #[error(transparent)]
    Bake(#[from] BakeError),
}

/// Settings for a generated voxel scene or animation.
#[cfg(feature = "generate_voxels")]
#[derive(Clone, Copy, Debug, Default)]
pub struct VoxelSceneSettings {
    /// Whether source voxel data is retained for queries and runtime modification.
    pub retain_voxel_data: bool,
    /// Whether generated mesh data is retained for CPU-side use, such as mesh picking or
    /// collider generation.
    pub retain_mesh_data: bool,
    /// Chunk edge length in voxels. Optional for `create_scene` and required
    /// for `create_editable_chunked_scene_with_settings`.
    pub chunk_size: Option<std::num::NonZeroU32>,
    /// Prepare surface meshes for Solari. Requires the `solari` Cargo feature
    /// and disables baked ambient occlusion.
    pub solari: bool,
}

#[cfg(feature = "generate_voxels")]
impl VoxelSceneSettings {
    fn prepare_models(self, models: &mut [VoxelModel]) -> Result<(), CreateVoxelSceneError> {
        if self.solari && !cfg!(feature = "solari") {
            return Err(CreateVoxelSceneError::SolariFeatureRequired);
        }
        let mut disabled_ao = false;
        for model in models {
            model.solari = self.solari;
            if self.solari {
                disabled_ao |= mesh::disable_baked_ambient_occlusion(&mut model.bake_settings);
            }
        }
        if disabled_ao {
            bevy::log::warn!(
                "Baked ambient occlusion is unsupported with Solari and will be disabled for the generated voxel scene"
            );
        }
        Ok(())
    }

    fn mesh_asset_usage(self) -> RenderAssetUsages {
        if self.retain_mesh_data {
            RenderAssetUsages::default()
        } else {
            RenderAssetUsages::RENDER_WORLD
        }
    }
}

/// Asset collections used to inspect and modify retained voxel models.
#[cfg(any(feature = "generate_voxels", feature = "modify_voxels"))]
#[derive(SystemParam)]
pub struct VoxelModelAssets<'w, 's> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    images: ResMut<'w, Assets<Image>>,
    models: ResMut<'w, Assets<VoxelModel>>,
    palettes: ResMut<'w, Assets<VoxelPalette>>,
    #[cfg_attr(not(feature = "modify_voxels"), allow(dead_code))]
    instances: Query<'w, 's, VoxelInstanceAssets>,
}

#[cfg(any(feature = "generate_voxels", feature = "modify_voxels"))]
impl VoxelModelAssets<'_, '_> {
    /// Get the retained voxel model attached to an entity.
    pub fn get_model(&self, entity: Entity) -> Option<&VoxelModel> {
        let instance = self.instances.get(entity).ok()?;
        self.models.get(&instance.model.0)
    }
}

/// Asset collections used to create runtime voxel scenes and animations.
#[cfg(feature = "generate_voxels")]
#[derive(SystemParam)]
pub struct VoxelSceneAssets<'w, 's> {
    model_assets: VoxelModelAssets<'w, 's>,
    scenes: ResMut<'w, Assets<WorldAsset>>,
}

#[cfg(feature = "generate_voxels")]
impl<'w, 's> VoxelSceneAssets<'w, 's> {
    /// Access the underlying voxel model assets.
    pub fn model_assets(&mut self) -> &mut VoxelModelAssets<'w, 's> {
        &mut self.model_assets
    }

    /// Add a generated voxel palette to the asset collection.
    pub fn add_palette(&mut self, palette: VoxelPalette) -> Handle<VoxelPalette> {
        self.model_assets.palettes.add(palette)
    }

    /// Create a voxel scene from supplied voxel data.
    pub fn create_scene(
        &mut self,
        mut model: VoxelModel,
        palette_handle: Handle<VoxelPalette>,
        settings: VoxelSceneSettings,
    ) -> Result<Handle<WorldAsset>, CreateVoxelSceneError> {
        settings.prepare_models(std::slice::from_mut(&mut model))?;
        let mesh_asset_usage = settings.mesh_asset_usage();
        let palette = self
            .model_assets
            .palettes
            .get(&palette_handle)
            .ok_or(CreateVoxelSceneError::PaletteUnavailable)?;
        let baked = mesh::bake_render_model(
            &model.grid,
            &palette.baked,
            &model.bake_settings,
            settings.chunk_size,
        )?;
        let mut shared_material = None;
        let mut render_meshes = Vec::with_capacity(baked.meshes.len());
        for (translation, atlas) in baked.meshes {
            let material = match &shared_material {
                Some(handle) => Handle::clone(handle),
                None => {
                    let mut material = palette.create_atlas_material(&atlas, |_, image| {
                        self.model_assets.images.add(image)
                    });
                    configure_material(&mut material, baked.average_ior, &model);
                    let handle = self.model_assets.materials.add(material);
                    if baked.share_material {
                        shared_material = Some(handle.clone());
                    }
                    handle
                }
            };
            let mesh = mesh::to_bevy_mesh(atlas.mesh, mesh_asset_usage, settings.solari);
            let bounds = baked.chunked.then(|| mesh.get_aabb()).flatten();
            let mesh = self.model_assets.meshes.add(mesh);
            render_meshes.push((translation, Mesh3d(mesh), MeshMaterial3d(material), bounds));
        }
        let cloud_image = baked.volume.as_ref().map(|cloud| {
            self.model_assets
                .images
                .add(cloud::create_cloud_image(cloud))
        });
        let model_size = model._size().as_vec3() * model.bake_settings.voxel_size;
        let model_source = settings
            .retain_voxel_data
            .then(|| VoxelModelSource(self.model_assets.models.add(model)));

        let mut world = World::new();
        let mut root = world.spawn((
            Transform::IDENTITY,
            Visibility::Visible,
            VoxelModelInstance,
            VoxelPaletteSource(palette_handle),
        ));
        if let Some(model_source) = model_source {
            root.insert(model_source);
        }
        if baked.chunked {
            root.insert(crate::StaticVoxelChunks);
        }
        for (translation, mesh, material, bounds) in render_meshes {
            let render = (mesh, material, VoxelMeshAssetUsage(mesh_asset_usage));
            if baked.chunked {
                root.with_children(|children| {
                    let mut child = children.spawn((
                        render,
                        Transform::from_translation(translation.into()),
                        Visibility::Inherited,
                    ));
                    #[cfg(feature = "solari")]
                    if settings.solari {
                        child.insert(mesh::SolariVoxelMesh);
                    }
                    if let Some(bounds) = bounds {
                        child.insert(bounds);
                    }
                });
            } else {
                root.insert(render);
                #[cfg(feature = "solari")]
                if settings.solari {
                    root.insert(mesh::SolariVoxelMesh);
                }
            }
        }
        if let Some(cloud_image) = cloud_image {
            root.insert(crate::VoxelCloudSource(cloud_image.clone()));
            root.with_child((
                FogVolume {
                    density_texture: Some(cloud_image),
                    absorption: 0.1,
                    ..Default::default()
                },
                Transform::from_scale(model_size),
            ));
        }
        let scene = WorldAsset::new(world);
        Ok(self.scenes.add(scene))
    }

    /// Create a voxel animation from supplied voxel frames.
    pub fn create_animation<I>(
        &mut self,
        frames: I,
        palette_handle: Handle<VoxelPalette>,
        settings: VoxelSceneSettings,
    ) -> Result<Handle<WorldAsset>, CreateVoxelSceneError>
    where
        I: IntoIterator<Item = VoxelModel>,
    {
        let mesh_asset_usage = settings.mesh_asset_usage();
        let mut frames: Vec<_> = frames.into_iter().collect();
        if frames.is_empty() {
            return Err(CreateVoxelSceneError::EmptyAnimation);
        }
        settings.prepare_models(&mut frames)?;
        let palette = self
            .model_assets
            .palettes
            .get(&palette_handle)
            .ok_or(CreateVoxelSceneError::PaletteUnavailable)?;
        let frame_count = frames.len();
        let prepared = frames
            .into_iter()
            .enumerate()
            .map(|(index, model)| {
                let (maybe_atlas, average_ior, maybe_cloud) = model.remesh(&palette.baked)?;
                let (maybe_mesh_handle, maybe_material_handle) =
                    maybe_atlas.map_or((None, None), |atlas| {
                        let mut material = palette.create_atlas_material(&atlas, |_, image| {
                            self.model_assets.images.add(image)
                        });
                        let mesh_handle = self.model_assets.meshes.add(mesh::to_bevy_mesh(
                            atlas.mesh,
                            mesh_asset_usage,
                            settings.solari,
                        ));
                        configure_material(&mut material, average_ior, &model);
                        (
                            Some(mesh_handle),
                            Some(self.model_assets.materials.add(material)),
                        )
                    });
                let cloud_image = maybe_cloud.map(|image| self.model_assets.images.add(image));
                let model_size = model._size().as_vec3() * model.bake_settings.voxel_size;
                let model_source = settings
                    .retain_voxel_data
                    .then(|| VoxelModelSource(self.model_assets.models.add(model)));
                Ok::<_, CreateVoxelSceneError>((
                    index,
                    model_source,
                    maybe_mesh_handle,
                    maybe_material_handle,
                    cloud_image,
                    model_size,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut world = World::new();
        let mut root = world.spawn((Transform::IDENTITY, Visibility::Visible));
        root.with_children(|spawner| {
            for (
                index,
                model_source,
                maybe_mesh_handle,
                maybe_material_handle,
                cloud_image,
                model_size,
            ) in prepared
            {
                let mut frame = spawner.spawn((
                    VoxelModelInstance,
                    VoxelPaletteSource(palette_handle.clone()),
                    FlipbookFrame(index),
                    Transform::IDENTITY,
                    if index == 0 {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    },
                ));
                if let Some(model_source) = model_source {
                    frame.insert(model_source);
                }
                if let Some(mesh_handle) = maybe_mesh_handle {
                    frame.insert((Mesh3d(mesh_handle), VoxelMeshAssetUsage(mesh_asset_usage)));
                    if let Some(material_handle) = maybe_material_handle {
                        frame.insert(MeshMaterial3d(material_handle));
                        #[cfg(feature = "solari")]
                        if settings.solari {
                            frame.insert(mesh::SolariVoxelMesh);
                        }
                    }
                }
                if let Some(cloud_image) = cloud_image {
                    frame.insert(crate::VoxelCloudSource(cloud_image.clone()));
                    frame.with_child((
                        FogVolume {
                            density_texture: Some(cloud_image),
                            absorption: 0.1,
                            ..Default::default()
                        },
                        Transform::from_scale(model_size),
                    ));
                }
            }
        });
        root.insert(FlipbookPlayer::from_frame_count(frame_count));
        let scene = WorldAsset::new(world);
        Ok(self.scenes.add(scene))
    }
}

pub(crate) fn configure_material(
    material: &mut StandardMaterial,
    average_ior: Option<f32>,
    model: &VoxelModel,
) {
    if let Some(ior) = average_ior {
        material.ior = ior;
        material.thickness = model._size().min_element() as f32 * model.bake_settings.voxel_size;
    } else {
        #[cfg(feature = "pbr_transmission_textures")]
        {
            material.specular_transmission_texture = None;
        }
        material.specular_transmission = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use bevy::{
        app::App,
        asset::Assets,
        camera::primitives::MeshAabb,
        ecs::hierarchy::Children,
        ecs::system::SystemState,
        math::{UVec3, Vec3, Vec3A},
        mesh::Mesh,
        prelude::Mesh3d,
        world_serialization::WorldAssetRoot,
    };
    #[cfg(feature = "solari")]
    use bevy::{camera::visibility::Visibility, solari::scene::RaytracingMesh3d};
    #[cfg(feature = "solari")]
    use flipbook::FlipbookFrame;
    #[cfg(feature = "solari")]
    use std::num::NonZeroU32;
    #[cfg(feature = "solari")]
    use vox_bake::{AmbientOcclusionSettings, TexturePackSettings, VoxelTextureMode};

    use crate::{
        CreateVoxelSceneError, SDF, VoxBakeSettings, Voxel, VoxelModel, VoxelModelInstance,
        VoxelModelSource, VoxelPalette, VoxelPaletteSource, VoxelSceneAssets, VoxelSceneSettings,
        test_support::setup_app,
    };

    #[cfg(feature = "solari")]
    #[test]
    fn generated_solari_scenes_and_active_animation_frame_use_raytracing_meshes() {
        let mut app = App::new();
        setup_app(&mut app);
        let model = SDF::cuboid(Vec3::splat(2.0)).voxelize(
            UVec3::splat(6),
            VoxBakeSettings {
                texture_mode: VoxelTextureMode::Packed(TexturePackSettings {
                    ambient_occlusion: Some(AmbientOcclusionSettings {
                        depth: 4,
                        intensity: 1.0,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Voxel(1),
        );
        let settings = VoxelSceneSettings {
            solari: true,
            chunk_size: NonZeroU32::new(2),
            ..Default::default()
        };
        let world = app.world_mut();
        let mut state = SystemState::<VoxelSceneAssets>::new(world);
        let mut assets = state.get_mut(world).unwrap();
        let palette = assets.add_palette(VoxelPalette::from_colors(
            vec![bevy::color::palettes::css::GREEN.into()],
            true,
        ));
        let scene = assets
            .create_scene(model.clone(), palette.clone(), settings)
            .unwrap();
        #[cfg(feature = "modify_voxels")]
        assert!(matches!(
            assets.create_editable_chunked_scene_with_settings(
                model.clone(),
                palette.clone(),
                VoxelSceneSettings::default(),
            ),
            Err(CreateVoxelSceneError::MissingEditableChunkSize)
        ));
        #[cfg(feature = "modify_voxels")]
        let editable = assets
            .create_editable_chunked_scene_with_settings(model.clone(), palette.clone(), settings)
            .unwrap();
        let animation = assets
            .create_animation([model.clone(), model], palette, settings)
            .unwrap();
        world.spawn(WorldAssetRoot(scene));
        #[cfg(feature = "modify_voxels")]
        world.spawn(WorldAssetRoot(editable));
        world.spawn(WorldAssetRoot(animation));
        app.update();

        let world = app.world_mut();
        let mut query = world.query::<(
            bevy::prelude::Entity,
            &Mesh3d,
            Option<&RaytracingMesh3d>,
            Option<&FlipbookFrame>,
        )>();
        let meshes = world.resource::<Assets<Mesh>>();
        let mut frames = [None; 2];
        let mut scene_meshes = 0;
        for (entity, raster, raytracing, frame) in query.iter(world) {
            let mesh = meshes.get(&raster.0).unwrap();
            assert!(mesh.contains_attribute(Mesh::ATTRIBUTE_TANGENT));
            assert!(!mesh.contains_attribute(Mesh::ATTRIBUTE_UV_1));
            if let Some(frame) = frame {
                frames[frame.0] = Some(entity);
                assert_eq!(raytracing.is_some(), frame.0 == 0);
            } else {
                scene_meshes += 1;
            }
            if frame.is_none_or(|frame| frame.0 == 0) {
                assert_eq!(raytracing.unwrap().0, raster.0);
            }
        }
        assert!(scene_meshes > 1);
        let [first, second] = frames.map(Option::unwrap);
        world.entity_mut(first).insert(Visibility::Hidden);
        world.entity_mut(second).insert(Visibility::Inherited);
        app.update();
        let world = app.world();
        assert!(world.get::<RaytracingMesh3d>(first).is_none());
        assert_eq!(
            world.get::<RaytracingMesh3d>(second).unwrap().0,
            world.get::<Mesh3d>(second).unwrap().0
        );
    }

    #[cfg(feature = "generate_voxels")]
    #[test]
    fn test_generate_voxels() {
        let mut app = App::new();
        setup_app(&mut app);
        let palette =
            VoxelPalette::from_colors(vec![bevy::color::palettes::css::GREEN.into()], true);
        let tall_box = SDF::cuboid(Vec3::new(0.5, 2.5, 0.5)).voxelize(
            UVec3::splat(6),
            VoxBakeSettings::default(),
            Voxel(1),
        );
        let world = app.world_mut();
        let mut state = SystemState::<VoxelSceneAssets>::new(world);
        let scene_handle = {
            let mut voxel_assets = state.get_mut(world).expect("voxel asset resources exist");
            let palette_handle = voxel_assets.add_palette(palette);
            assert!(matches!(
                voxel_assets.create_animation(
                    std::iter::empty(),
                    palette_handle.clone(),
                    VoxelSceneSettings::default(),
                ),
                Err(CreateVoxelSceneError::EmptyAnimation)
            ));
            voxel_assets
                .create_scene(tall_box, palette_handle, VoxelSceneSettings::default())
                .expect("voxel scene created")
        };
        state.apply(world);
        let scene_root = world.spawn(WorldAssetRoot(scene_handle)).id();
        app.update();
        let entity = app
            .world()
            .get::<Children>(scene_root)
            .expect("children")
            .first()
            .expect("model entity");

        assert!(app.world().get::<VoxelModelInstance>(*entity).is_some());
        assert!(app.world().get::<VoxelPaletteSource>(*entity).is_some());
        assert!(
            app.world().get::<VoxelModelSource>(*entity).is_none(),
            "default settings discard the source voxel grid"
        );
        assert_eq!(app.world().resource::<Assets<VoxelModel>>().len(), 0);

        let mesh_handle = &app.world().get::<Mesh3d>(*entity).expect("voxel mesh").0;
        let mesh = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(mesh_handle)
            .expect("mesh generated");
        assert_eq!(
            mesh.get_aabb().expect("aabb").half_extents,
            Vec3A::new(0.5, 2.5, 0.5)
        );
        assert_eq!(
            mesh.count_vertices(),
            6 * 4,
            "resulting mesh should have 6 quads"
        );
    }
}
