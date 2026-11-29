use std::{error::Error, fmt, num::NonZeroU32, sync::OnceLock};

use crate::bevel::{BevelRegion, QuadMapping, append_beveled};
use crate::{
    BakedImage, BakedMesh, BakedMeshAtlas, BakedPalette, BakedPixelFormat, BakedQuad, BakedVolume,
    TextureMipPolicy, VoxBakeSettings, VoxelGrid, VoxelMesher, VoxelTextureMode,
    ambient_occlusion_quad_uvs, ambient_occlusion_stencil, bake_quad_geometry, classify_voxels,
    pack_atlas_rectangles, packed_quad_uvs, paint_ambient_occlusion_island, paint_palette_island,
    palette_quad_uvs,
};

/// Fully baked surface, volume, and optical data for one voxel model.
#[derive(Clone, Debug, PartialEq)]
pub struct BakedModel {
    /// Surface mesh and material atlases, when the model has surface voxels.
    pub surface: Option<BakedMeshAtlas>,
    /// Cloud-density volume, when the model contains media voxels.
    pub volume: Option<BakedVolume>,
    /// Mean index of refraction across translucent surface voxels.
    pub average_ior: Option<f32>,
    /// Unpadded model dimensions in right-handed Y-up coordinates.
    pub dimensions: [u32; 3],
}

/// Failure encountered while baking a voxel model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BakeError {
    /// Material texture islands could not fit within the configured maximum dimension.
    MaterialAtlasTooLarge,
    /// Ambient-occlusion texture islands could not fit within the configured maximum dimension.
    AmbientOcclusionAtlasTooLarge,
}

impl fmt::Display for BakeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MaterialAtlasTooLarge => {
                formatter.write_str("voxel mesh atlas exceeds the maximum texture size")
            }
            Self::AmbientOcclusionAtlasTooLarge => formatter
                .write_str("voxel ambient-occlusion atlas exceeds the maximum texture size"),
        }
    }
}

impl Error for BakeError {}

/// Bake one engine-independent voxel model into surface and volume representations.
pub fn bake_model(
    grid: &VoxelGrid,
    palette: &BakedPalette,
    settings: &VoxBakeSettings,
) -> Result<BakedModel, BakeError> {
    let classified = classify_voxels(
        &grid.voxels,
        settings.texture_mode,
        &palette.indices_of_refraction,
        &palette.density_for_voxel,
    );
    let volume = if classified.has_cloud {
        extract_volume(grid, &palette.density_for_voxel)
    } else {
        None
    };
    let surface = classified
        .has_surface
        .then(|| {
            let quads = crate::greedy_mesh_quads(&classified.voxels, grid.dimensions);
            bake_surface(
                grid.dimensions,
                &classified.voxels,
                settings,
                quads,
                mesh_position_offset(grid, settings),
                grid.padding >= 2,
                None,
            )
        })
        .transpose()?;
    Ok(BakedModel {
        surface,
        volume,
        average_ior: classified.average_ior,
        dimensions: grid.model_dimensions,
    })
}

/// Greedy mesh chunks positioned in the original model's local space.
#[derive(Clone, Debug, PartialEq)]
pub struct BakedModelChunks {
    /// Chunk translations and their non-empty surface meshes.
    pub surfaces: Vec<([f32; 3], BakedMeshAtlas)>,
    /// Cloud-density volume at the original model size.
    pub volume: Option<BakedVolume>,
    /// Mean index of refraction across the original model.
    pub average_ior: Option<f32>,
}

/// Bake chunks using neighbouring voxels for visibility, bevels, and AO.
///
/// Both mesher styles return a chunk collection, including for an empty model.
pub fn bake_model_chunks(
    grid: &VoxelGrid,
    palette: &BakedPalette,
    settings: &VoxBakeSettings,
    chunk_size: NonZeroU32,
) -> Result<Option<BakedModelChunks>, BakeError> {
    let classified = classify_voxels(
        &grid.voxels,
        settings.texture_mode,
        &palette.indices_of_refraction,
        &palette.density_for_voxel,
    );
    let volume = classified
        .has_cloud
        .then(|| extract_volume(grid, &palette.density_for_voxel))
        .flatten();
    let mut surfaces = Vec::new();
    let edge = chunk_size.get();
    let [nx, ny, nz] = grid.model_dimensions.map(|axis| axis.div_ceil(edge));
    if classified.has_surface {
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let key = [x, y, z];
                    if let Some(surface) =
                        bake_chunk(grid, settings, chunk_size, key, |origin, dimensions| {
                            copy_chunk(grid, &classified.voxels, origin, dimensions)
                        })?
                    {
                        surfaces.push(surface);
                    }
                }
            }
        }
    }

    Ok(Some(BakedModelChunks {
        surfaces,
        volume,
        average_ior: classified.average_ior,
    }))
}

/// Remesh one palette-mode greedy chunk, reading its one-voxel visibility halo.
///
/// The key is a chunk index in model space, so its voxel origin is the key
/// multiplied by the chunk size. Empty and out-of-bounds chunks return `None`.
///
/// # Panics
///
/// The settings must use palette textures and greedy meshing.
pub fn bake_palette_chunk(
    grid: &VoxelGrid,
    palette: &BakedPalette,
    settings: &VoxBakeSettings,
    chunk_size: NonZeroU32,
    key: [u32; 3],
) -> Option<([f32; 3], BakedMeshAtlas)> {
    assert_eq!(settings.texture_mode, VoxelTextureMode::Palette);
    bake_greedy_chunk(grid, palette, settings, chunk_size, key)
        .expect("palette meshes do not require atlas packing")
}

/// Bake one greedy chunk and its atlases, sampling neighbouring voxels for visibility and AO.
///
/// The key is a chunk index in model space. Empty and out-of-bounds chunks return `None`.
///
/// # Panics
///
/// The settings must use greedy meshing.
pub fn bake_greedy_chunk(
    grid: &VoxelGrid,
    palette: &BakedPalette,
    settings: &VoxBakeSettings,
    chunk_size: NonZeroU32,
    key: [u32; 3],
) -> Result<Option<([f32; 3], BakedMeshAtlas)>, BakeError> {
    assert_eq!(settings.mesher, VoxelMesher::Greedy);
    bake_model_chunk(grid, palette, settings, chunk_size, key)
}

/// Bake one chunk with its own texture mappings and any neighbouring bevel sources.
pub fn bake_model_chunk(
    grid: &VoxelGrid,
    palette: &BakedPalette,
    settings: &VoxBakeSettings,
    chunk_size: NonZeroU32,
    key: [u32; 3],
) -> Result<Option<([f32; 3], BakedMeshAtlas)>, BakeError> {
    bake_chunk(grid, settings, chunk_size, key, |origin, dimensions| {
        let voxels = copy_chunk(grid, &grid.voxels, origin, dimensions);
        classify_voxels(
            &voxels,
            settings.texture_mode,
            &palette.indices_of_refraction,
            &palette.density_for_voxel,
        )
        .voxels
    })
}

fn copy_chunk<T: Copy>(
    grid: &VoxelGrid,
    source: &[T],
    origin: [u32; 3],
    dimensions: [u32; 3],
) -> Vec<T> {
    let mut voxels = Vec::with_capacity(dimensions.iter().product::<u32>() as usize);
    for z in 0..dimensions[2] {
        for y in 0..dimensions[1] {
            let index = grid.linearize([origin[0], origin[1] + y, origin[2] + z]);
            voxels.extend_from_slice(&source[index..index + dimensions[0] as usize]);
        }
    }
    voxels
}

fn bake_chunk(
    grid: &VoxelGrid,
    settings: &VoxBakeSettings,
    chunk_size: NonZeroU32,
    key: [u32; 3],
    read_voxels: impl FnOnce([u32; 3], [u32; 3]) -> Vec<crate::VisibleVoxel>,
) -> Result<Option<([f32; 3], BakedMeshAtlas)>, BakeError> {
    let edge = chunk_size.get();
    let padding = grid.padding / 2;
    let start = key.map(|axis| axis.saturating_mul(edge).saturating_add(padding));
    // The full greedy mesher skips one storage cell around the model.
    let first = start.map(|axis| axis.max(1));
    let size: [u32; 3] = std::array::from_fn(|axis| {
        start[axis]
            .saturating_add(edge)
            .min(grid.dimensions[axis].saturating_sub(1))
            .saturating_sub(first[axis])
    });
    if size.contains(&0) {
        return Ok(None);
    }
    // The AO stencil can reach depth voxels beyond any side of the owned cells.
    // Clip the copied halo at the grid edge, where AO already treats samples as empty.
    let beveled = settings.mesher == VoxelMesher::Beveled && grid.padding >= 2;
    let donors = u32::from(beveled);
    let halo = settings
        .texture_mode
        .baked_ambient_occlusion()
        .map_or(1, |ao| ao.depth as u32)
        + donors;
    let origin = first.map(|axis| axis.saturating_sub(halo));
    let dimensions = std::array::from_fn(|axis| {
        (first[axis] + size[axis])
            .saturating_add(halo)
            .min(grid.dimensions[axis])
            - origin[axis]
    });
    let local_first: [u32; 3] = std::array::from_fn(|axis| first[axis] - origin[axis]);
    let voxels = read_voxels(origin, dimensions);
    let local_end: [u32; 3] = std::array::from_fn(|axis| local_first[axis] + size[axis]);
    let quads = crate::mesh::greedy_mesh_quads_in_extent(
        &voxels,
        dimensions,
        local_first.map(|axis| (axis - 1).saturating_sub(donors)),
        std::array::from_fn(|axis| (local_end[axis] + donors).min(dimensions[axis] - 1)),
    );
    let owned = beveled.then(|| BevelRegion {
        first: glam::IVec3::from_array(local_first.map(|axis| axis as i32)),
        end: glam::IVec3::from_array(local_end.map(|axis| axis as i32)),
    });
    if quads.is_empty()
        || owned.is_some_and(|region| !quads.iter().any(|quad| region.intersects_quad(quad)))
    {
        return Ok(None);
    }
    let atlas = bake_surface(
        dimensions,
        &voxels,
        settings,
        quads,
        local_first.map(|axis| axis as f32 * settings.voxel_size),
        beveled,
        owned,
    )?;
    if atlas.mesh.indices.is_empty() {
        return Ok(None);
    }
    let model_offset = settings.mesh_offset.to_array();
    let translation = std::array::from_fn(|axis| {
        ((first[axis] - padding) as f32 - grid.model_dimensions[axis] as f32 * model_offset[axis])
            * settings.voxel_size
    });
    Ok(Some((translation, atlas)))
}

fn mesh_position_offset(grid: &VoxelGrid, settings: &VoxBakeSettings) -> [f32; 3] {
    std::array::from_fn(|axis| {
        grid.model_dimensions[axis] as f32
            * settings.voxel_size
            * settings.mesh_offset.to_array()[axis]
            + (grid.padding / 2) as f32 * settings.voxel_size
    })
}

#[allow(clippy::too_many_arguments)]
fn bake_surface(
    dimensions: [u32; 3],
    voxels: &[crate::VisibleVoxel],
    settings: &VoxBakeSettings,
    quads: Vec<BakedQuad>,
    position_offset: [f32; 3],
    padded: bool,
    owned: Option<BevelRegion>,
) -> Result<BakedMeshAtlas, BakeError> {
    let ao_settings = settings.texture_mode.baked_ambient_occlusion();
    let pack_settings = match settings.texture_mode {
        VoxelTextureMode::Packed(mut pack) => {
            if pack.mip_policy.max_lod() > 0 {
                let mip_alignment = pack.mip_policy.alignment();
                pack.padding = pack.padding.max(mip_alignment);
                pack.alignment = common_alignment(pack.alignment, mip_alignment);
            }
            if ao_settings.is_some() {
                pack.padding = pack.padding.max(1);
            }
            Some(pack)
        }
        VoxelTextureMode::Palette => None,
    };
    let material_layout = match pack_settings {
        Some(pack) => pack_atlas_rectangles(
            &quads
                .iter()
                .map(|quad| (quad.width, quad.height))
                .collect::<Vec<_>>(),
            pack.padding,
            pack.alignment,
            pack.max_dimension,
            pack.mip_policy.alignment(),
        )
        .ok_or(BakeError::MaterialAtlasTooLarge)?,
        None => crate::PackedAtlas {
            width: 16,
            height: 16,
            rectangles: vec![crate::AtlasRect { x: 0, y: 0 }; quads.len()],
        },
    };
    let ao_layout = if ao_settings.is_some() {
        let pack = pack_settings.expect("AO is available only for packed textures");
        Some(
            pack_atlas_rectangles(
                &quads
                    .iter()
                    .map(|quad| (quad.width + 1, quad.height + 1))
                    .collect::<Vec<_>>(),
                pack.padding,
                pack.alignment,
                pack.max_dimension,
                pack.mip_policy.alignment(),
            )
            .ok_or(BakeError::AmbientOcclusionAtlasTooLarge)?,
        )
    } else {
        None
    };

    let vertex_count = quads.len() * 4;
    let mut mesh = BakedMesh {
        positions: Vec::with_capacity(vertex_count),
        normals: Vec::with_capacity(vertex_count),
        uv0: Vec::with_capacity(vertex_count),
        uv1: ao_settings.map(|_| Vec::with_capacity(vertex_count)),
        indices: Vec::with_capacity(quads.len() * 6),
    };
    let mut palette_indices = if pack_settings.is_some() {
        vec![0; (material_layout.width * material_layout.height) as usize]
    } else {
        (0..=u8::MAX).collect()
    };
    let mut used = [false; 256];
    let mut ao_image = ao_layout.as_ref().map(|layout| BakedImage {
        width: layout.width,
        height: layout.height,
        format: BakedPixelFormat::R8Linear,
        pixels: vec![u8::MAX; (layout.width * layout.height) as usize],
    });
    type Stencils = [Vec<crate::ambient_occlusion::AmbientOcclusionSample>; 6];
    static AO_STENCILS: [OnceLock<Stencils>; 8] = [const { OnceLock::new() }; 8];
    let ao_stencils = ao_settings.map(|ao| {
        AO_STENCILS[ao.depth - 1]
            .get_or_init(|| std::array::from_fn(|face| ambient_occlusion_stencil(face, ao.depth)))
    });

    let beveled = settings.mesher == VoxelMesher::Beveled && padded;
    let mut mappings = Vec::with_capacity(if beveled { quads.len() } else { 0 });
    for (index, quad) in quads.iter().enumerate() {
        if !beveled {
            append_geometry(&mut mesh, quad, settings.voxel_size, position_offset);
        }
        let mut ao_uvs = None;
        let material_uvs;
        let rect = material_layout.rectangles[index];
        if let Some(pack) = pack_settings {
            material_uvs = packed_quad_uvs(
                rect,
                pack.padding,
                [quad.width, quad.height],
                [material_layout.width, material_layout.height],
            );
            paint_palette_island(
                &mut palette_indices,
                material_layout.width,
                rect,
                quad,
                voxels,
                dimensions,
                pack.padding,
                &mut used,
            );
            if let (Some(layout), Some(image), Some(uvs), Some(stencils), Some(ao)) = (
                ao_layout.as_ref(),
                ao_image.as_mut(),
                mesh.uv1.as_mut(),
                ao_stencils.as_ref(),
                ao_settings,
            ) {
                let ao_rect = layout.rectangles[index];
                let corners = ambient_occlusion_quad_uvs(
                    ao_rect,
                    pack.padding,
                    [quad.width, quad.height],
                    [layout.width, layout.height],
                );
                if beveled {
                    ao_uvs = Some(corners);
                } else {
                    uvs.extend_from_slice(&corners);
                }
                paint_ambient_occlusion_island(
                    image,
                    ao_rect,
                    quad,
                    voxels,
                    dimensions,
                    pack.padding,
                    &stencils[quad.face_index],
                    ao.intensity,
                );
            }
        } else {
            let palette_index = voxels[crate::linearize(quad.minimum, dimensions)].index;
            used[palette_index as usize] = true;
            material_uvs = palette_quad_uvs(palette_index);
        }
        if beveled {
            mappings.push(QuadMapping {
                material: material_uvs,
                ao: ao_uvs,
            });
        } else {
            mesh.uv0.extend_from_slice(&material_uvs);
        }
    }

    if beveled {
        let emitted = append_beveled(
            &mut mesh,
            &quads,
            &mappings,
            voxels,
            dimensions,
            settings.voxel_size,
            position_offset,
            owned,
        );
        if owned.is_some() {
            used = emitted;
        }
    }

    Ok(BakedMeshAtlas {
        mesh,
        width: material_layout.width,
        height: material_layout.height,
        palette_indices,
        used_palette_indices: used
            .iter()
            .enumerate()
            .filter_map(|(i, used)| used.then_some(i as u8))
            .collect(),
        ambient_occlusion: ao_image,
        mip_policy: pack_settings.map_or(TextureMipPolicy::Disabled, |pack| pack.mip_policy),
    })
}

fn append_geometry(mesh: &mut BakedMesh, quad: &BakedQuad, voxel_size: f32, offset: [f32; 3]) {
    let geometry = bake_quad_geometry(quad, voxel_size, offset, mesh.positions.len() as u32);
    mesh.positions.extend_from_slice(&geometry.positions);
    mesh.normals.extend_from_slice(&geometry.normals);
    mesh.indices.extend_from_slice(&geometry.indices);
}

fn extract_volume(grid: &VoxelGrid, density: &[Option<f32>]) -> Option<BakedVolume> {
    if grid.padding == 2 {
        return crate::extract_cloud_volume(&grid.voxels, grid.dimensions, density);
    }
    let densities = grid
        .voxels
        .iter()
        .map(|voxel| {
            let value = density[voxel.0 as usize];
            value.unwrap_or(0.0)
        })
        .collect();
    Some(BakedVolume {
        dimensions: grid.model_dimensions,
        densities,
    })
}

fn common_alignment(left: u32, right: u32) -> u32 {
    let left = left.max(1);
    let right = right.max(1);
    let mut a = left;
    let mut b = right;
    while b != 0 {
        (a, b) = (b, a % b);
    }
    left.saturating_div(a).saturating_mul(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BakedMaterial, RawVoxel};

    #[test]
    fn chunked_ao_matches_model_bake_across_wide_halos() {
        fn samples(
            meshes: impl IntoIterator<Item = ([f32; 3], BakedMeshAtlas)>,
        ) -> Vec<([i32; 3], [i32; 3], u8)> {
            let mut result = Vec::new();
            for (translation, atlas) in meshes {
                let image = atlas.ambient_occlusion.unwrap();
                for ((position, normal), uv) in atlas
                    .mesh
                    .positions
                    .iter()
                    .zip(&atlas.mesh.normals)
                    .zip(atlas.mesh.uv1.unwrap())
                {
                    let position = std::array::from_fn(|axis| {
                        (position[axis] + translation[axis]).round() as i32
                    });
                    let x = (uv[0] * image.width as f32) as u32;
                    let y = (uv[1] * image.height as f32) as u32;
                    result.push((
                        position,
                        normal.map(|axis| axis as i32),
                        image.pixels[(x + y * image.width) as usize],
                    ));
                }
            }
            result.sort_unstable();
            result
        }

        let palette = BakedPalette::new(vec![BakedMaterial::default()], true);
        for mesh_outer_faces in [true, false] {
            let mut grid = VoxelGrid::empty([8, 6, 6], mesh_outer_faces);
            let pad = grid.padding / 2;
            // Isolated faces retain the same corner layout regardless of chunk size.
            for point in [[1, 1, 1], [4, 1, 1], [3, 3, 3]] {
                let index = grid.linearize(point.map(|axis| axis + pad));
                grid.voxels[index] = RawVoxel(0);
            }
            let settings = VoxBakeSettings {
                mesh_outer_faces,
                texture_mode: VoxelTextureMode::Packed(crate::TexturePackSettings {
                    ambient_occlusion: Some(crate::AmbientOcclusionSettings {
                        depth: 3,
                        intensity: 1.0,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let whole = bake_model(&grid, &palette, &settings)
                .unwrap()
                .surface
                .unwrap();
            let expected = samples([([0.0; 3], whole)]);
            assert!(expected.iter().any(|&(_, _, ao)| ao < 255));
            for edge in [1, 2, 3, 8] {
                let edge = NonZeroU32::new(edge).unwrap();
                let chunked = bake_model_chunks(&grid, &palette, &settings, edge)
                    .unwrap()
                    .unwrap();
                assert_eq!(samples(chunked.surfaces), expected);
            }
        }
    }

    #[test]
    fn chunked_palette_mesh_matches_whole_model_faces() {
        fn unit_faces(
            meshes: impl IntoIterator<Item = ([f32; 3], BakedMeshAtlas)>,
        ) -> Vec<([i32; 3], [i32; 3], u8)> {
            let mut faces = Vec::new();
            for (translation, atlas) in meshes {
                let mesh = atlas.mesh;
                for (quad, vertices) in mesh.positions.chunks_exact(4).enumerate() {
                    let normal = mesh.normals[quad * 4].map(|value| value as i32);
                    let axis = normal.iter().position(|&value| value != 0).unwrap();
                    let min: [i32; 3] = std::array::from_fn(|axis| {
                        (vertices.iter().map(|p| p[axis]).reduce(f32::min).unwrap()
                            + translation[axis])
                            .round() as i32
                    });
                    let max: [i32; 3] = std::array::from_fn(|i| {
                        if i == axis {
                            min[i] + 1
                        } else {
                            (vertices.iter().map(|p| p[i]).reduce(f32::max).unwrap()
                                + translation[i])
                                .round() as i32
                        }
                    });
                    let [u, v] = mesh.uv0[quad * 4].map(|uv| (uv * 16.0) as u8);
                    for z in min[2]..max[2] {
                        for y in min[1]..max[1] {
                            for x in min[0]..max[0] {
                                faces.push(([x, y, z], normal, u + v * 16));
                            }
                        }
                    }
                }
            }
            faces.sort_unstable();
            faces
        }

        let palette = BakedPalette::new(
            vec![
                BakedMaterial::default(),
                BakedMaterial {
                    translucency: 1.0,
                    refraction_index: 1.5,
                    ..Default::default()
                },
                BakedMaterial {
                    density: 1.0,
                    ..Default::default()
                },
            ],
            true,
        );
        for mesh_outer_faces in [true, false] {
            let settings = VoxBakeSettings {
                mesh_outer_faces,
                mesh_offset: crate::UnitOffset::CENTER_BASE,
                voxel_size: 1.0,
                mesher: VoxelMesher::Greedy,
                texture_mode: VoxelTextureMode::Palette,
                ..Default::default()
            };
            let mut grid = VoxelGrid::empty([6, 5, 4], mesh_outer_faces);
            let pad = grid.padding / 2;
            for z in 0..4 {
                for y in 0..5 {
                    for x in 0..6 {
                        let index = grid.linearize([x + pad, y + pad, z + pad]);
                        grid.voxels[index] = match (x, y, z) {
                            (1 | 2, 1, 1) => RawVoxel(1),
                            (3, 2, 2) => RawVoxel(2),
                            _ => RawVoxel(0),
                        };
                    }
                }
            }
            let whole = bake_model(&grid, &palette, &settings).unwrap();
            let expected = unit_faces([([0.0; 3], whole.surface.unwrap())]);
            for edge in [1, 2, 3, 16] {
                let chunked =
                    bake_model_chunks(&grid, &palette, &settings, NonZeroU32::new(edge).unwrap())
                        .unwrap()
                        .unwrap();
                assert_eq!(
                    unit_faces(chunked.surfaces),
                    expected,
                    "outer faces {mesh_outer_faces}, edge {edge}"
                );
                assert_eq!(chunked.average_ior, whole.average_ior);
                assert_eq!(chunked.volume, whole.volume);
            }
        }
    }

    #[test]
    fn half_voxel_bevel_meets_at_face_centers_on_a_single_voxel() {
        let mut grid = VoxelGrid::empty([1; 3], true);
        let center = grid.linearize([1; 3]);
        grid.voxels[center] = RawVoxel(0);
        let palette = BakedPalette::new(vec![BakedMaterial::default()], true);
        let settings = VoxBakeSettings {
            mesher: VoxelMesher::Beveled,
            ..Default::default()
        };
        let mesh = bake_model(&grid, &palette, &settings)
            .unwrap()
            .surface
            .unwrap()
            .mesh;
        assert_eq!(mesh.indices.len(), 8 * 3);
        assert!(mesh.positions.iter().all(|position| {
            position
                .iter()
                .map(|component| component.abs())
                .sum::<f32>()
                == 0.5
                && position
                    .iter()
                    .filter(|&&component| component != 0.0)
                    .count()
                    == 1
        }));
    }

    #[test]
    fn bevel_bridges_diagonal_strokes_in_each_plane() {
        let palette = BakedPalette::new(vec![BakedMaterial::default()], true);
        let settings = VoxBakeSettings {
            mesher: VoxelMesher::Beveled,
            ..Default::default()
        };
        for axis in 0..3 {
            let u = (axis + 1) % 3;
            let v = (axis + 2) % 3;
            let mut dimensions = [2; 3];
            dimensions[axis] = 1;
            let mut grid = VoxelGrid::empty(dimensions, true);
            let first = grid.linearize([1; 3]);
            let mut second = [2; 3];
            second[axis] = 1;
            let second = grid.linearize(second);
            grid.voxels[first] = RawVoxel(0);
            grid.voxels[second] = RawVoxel(0);
            let mesh = bake_model(&grid, &palette, &settings)
                .unwrap()
                .surface
                .unwrap()
                .mesh;
            // The contour through the center plane crosses between the two
            // occupied voxels on both sides of the bridge.
            for sign in [-0.5, 0.5] {
                let mut a = [0.0; 3];
                let mut b = [0.0; 3];
                a[u] = sign;
                b[v] = -sign;
                assert!(
                    mesh.indices.chunks_exact(3).any(|triangle| {
                        let positions = [triangle[0], triangle[1], triangle[2]]
                            .map(|index| mesh.positions[index as usize]);
                        positions.contains(&a) && positions.contains(&b)
                    }),
                    "missing bridge on axis {axis}, side {sign}"
                );
            }
        }
    }

    #[test]
    fn beveled_box_keeps_six_greedy_planes_and_outward_chamfers() {
        use glam::Vec3;

        let mut grid = VoxelGrid::empty([12, 8, 6], true);
        for z in 1..7 {
            for y in 1..9 {
                for x in 1..13 {
                    let index = grid.linearize([x, y, z]);
                    grid.voxels[index] = RawVoxel(0);
                }
            }
        }
        let palette = BakedPalette::new(vec![BakedMaterial::default()], true);
        let settings = VoxBakeSettings {
            mesher: VoxelMesher::Beveled,
            ..Default::default()
        };
        let mesh = bake_model(&grid, &palette, &settings)
            .unwrap()
            .surface
            .unwrap()
            .mesh;
        let axial_vertices = mesh
            .normals
            .iter()
            .filter(|normal| {
                normal
                    .iter()
                    .filter(|component| component.abs() > 0.0)
                    .count()
                    == 1
            })
            .count();
        assert_eq!(axial_vertices, 24);
        assert!(
            mesh.normals
                .iter()
                .any(|n| n.iter().all(|component| component.abs() > 0.0))
        );
        for triangle in mesh.indices.chunks_exact(3) {
            let a = Vec3::from_array(mesh.positions[triangle[0] as usize]);
            let b = Vec3::from_array(mesh.positions[triangle[1] as usize]);
            let c = Vec3::from_array(mesh.positions[triangle[2] as usize]);
            assert!((b - a).cross(c - a).dot(a + b + c) > 0.0);
        }
    }

    #[test]
    fn bevels_handle_all_local_occupancy_patterns_in_both_texture_modes() {
        fn surface_measure(mesh: &BakedMesh, translation: [f32; 3]) -> (f32, f32) {
            use glam::Vec3;
            let mut area = 0.0;
            let mut volume = 0.0;
            for triangle in mesh.indices.chunks_exact(3) {
                let [a, b, c] = std::array::from_fn(|i| {
                    Vec3::from_array(mesh.positions[triangle[i] as usize])
                        + Vec3::from_array(translation)
                });
                let cross = (b - a).cross(c - a);
                area += cross.length() * 0.5;
                volume += a.dot(cross) / 6.0;
            }
            (area, volume)
        }

        fn bevel_triangles(
            atlas: &BakedMeshAtlas,
            translation: [f32; 3],
        ) -> Vec<([i32; 3], [([i32; 3], u8); 3])> {
            let mesh = &atlas.mesh;
            let mut result = Vec::new();
            for triangle in mesh.indices.chunks_exact(3) {
                let normal = mesh.normals[triangle[0] as usize];
                if normal.iter().filter(|axis| **axis != 0.0).count() < 2 {
                    continue;
                }
                let mut vertices = std::array::from_fn(|i| {
                    let index = triangle[i] as usize;
                    let position = std::array::from_fn(|axis| {
                        ((mesh.positions[index][axis] + translation[axis]) * 24.0).round() as i32
                    });
                    let [u, v] = mesh.uv0[index];
                    let texel = (u * atlas.width as f32) as usize
                        + (v * atlas.height as f32) as usize * atlas.width as usize;
                    (position, atlas.palette_indices[texel])
                });
                vertices.sort_unstable();
                result.push((normal.map(|axis| (axis * 100.0).round() as i32), vertices));
            }
            result
        }

        let palette = BakedPalette::new(
            vec![
                BakedMaterial::default(),
                BakedMaterial {
                    metalness: 1.0,
                    ..Default::default()
                },
            ],
            true,
        );
        for texture_mode in [
            VoxelTextureMode::Palette,
            VoxelTextureMode::Packed(crate::TexturePackSettings {
                ambient_occlusion: Some(crate::AmbientOcclusionSettings::default()),
                mip_policy: TextureMipPolicy::Limited { max_lod: 1 },
                ..Default::default()
            }),
        ] {
            let settings = VoxBakeSettings {
                mesher: VoxelMesher::Beveled,
                texture_mode,
                ..Default::default()
            };
            for mask in 1..256 {
                let mut grid = VoxelGrid::empty([2; 3], true);
                for corner in 0..8 {
                    if mask & (1 << corner) != 0 {
                        let index =
                            grid.linearize(std::array::from_fn(|axis| 1 + ((corner >> axis) & 1)));
                        grid.voxels[index] = RawVoxel((corner % 2) as u8);
                    }
                }
                let atlas = bake_model(&grid, &palette, &settings)
                    .unwrap()
                    .surface
                    .unwrap();
                let mesh = &atlas.mesh;
                let (whole_area, whole_volume) = surface_measure(mesh, [0.0; 3]);
                let chunks =
                    bake_model_chunks(&grid, &palette, &settings, NonZeroU32::new(1).unwrap())
                        .unwrap()
                        .unwrap();
                let (mut area, mut volume) = (0.0, 0.0);
                let mut expected_bevels = bevel_triangles(&atlas, [0.0; 3]);
                let mut actual_bevels = Vec::new();
                for (translation, chunk) in chunks.surfaces {
                    let (part_area, part_volume) = surface_measure(&chunk.mesh, translation);
                    actual_bevels.extend(bevel_triangles(&chunk, translation));
                    area += part_area;
                    volume += part_volume;
                    assert_eq!(chunk.mesh.positions.len(), chunk.mesh.uv0.len());
                    assert_eq!(
                        chunk.mesh.uv1.as_ref().map(Vec::len),
                        mesh.uv1.as_ref().map(|_| chunk.mesh.positions.len())
                    );
                }
                expected_bevels.sort_unstable();
                actual_bevels.sort_unstable();
                assert_eq!(
                    expected_bevels, actual_bevels,
                    "beveled triangles or materials differ for mask {mask}"
                );
                assert!(
                    (whole_area - area).abs() < 0.0001,
                    "area differs for mask {mask} in {texture_mode:?}: {whole_area} vs {area}"
                );
                assert!(
                    (whole_volume - volume).abs() < 0.0001,
                    "volume differs for mask {mask} in {texture_mode:?}"
                );
                assert!(!mesh.indices.is_empty());
                assert_eq!(mesh.positions.len(), mesh.uv0.len());
                assert_eq!(mesh.positions.len(), mesh.normals.len());
                if let Some(uvs) = &mesh.uv1 {
                    assert_eq!(mesh.positions.len(), uvs.len());
                }
                for (uv, normal) in mesh.uv0.iter().zip(&mesh.normals) {
                    if normal
                        .iter()
                        .filter(|component| component.abs() > 0.0)
                        .count()
                        > 1
                    {
                        let [x, y] = [atlas.width, atlas.height].map(|size| size as f32);
                        let index =
                            (uv[0] * x) as usize + atlas.width as usize * (uv[1] * y) as usize;
                        assert!(
                            atlas
                                .used_palette_indices
                                .contains(&atlas.palette_indices[index])
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bevel_trims_opaque_backing_at_glass_boundary() {
        let mut grid = VoxelGrid::empty([2, 1, 1], true);
        let opaque = grid.linearize([1, 1, 1]);
        let glass = grid.linearize([2, 1, 1]);
        grid.voxels[opaque] = RawVoxel(0);
        grid.voxels[glass] = RawVoxel(1);
        let palette = BakedPalette::new(
            vec![
                BakedMaterial::default(),
                BakedMaterial {
                    translucency: 1.0,
                    ..Default::default()
                },
            ],
            true,
        );
        let settings = VoxBakeSettings {
            mesher: VoxelMesher::Beveled,
            texture_mode: VoxelTextureMode::Palette,
            ..Default::default()
        };
        let model = bake_model(&grid, &palette, &settings).unwrap();
        assert_eq!(model.average_ior, Some(1.5));
        let mesh = model.surface.unwrap().mesh;
        let mut found_backing = false;
        for ((position, normal), uv) in mesh.positions.iter().zip(&mesh.normals).zip(&mesh.uv0) {
            let [x, y, z] = *position;
            if x == 0.0 && *normal == [1.0, 0.0, 0.0] {
                found_backing = true;
                assert!(y.abs() + z.abs() <= 0.5);
                assert_eq!(*uv, palette_quad_uvs(0)[0]);
            }
        }
        assert!(found_backing);
    }

    #[test]
    fn complete_bake_produces_surface_and_volume_results() {
        let mut surface_grid = VoxelGrid::empty([1; 3], true);
        let center = surface_grid.linearize([1; 3]);
        surface_grid.voxels[center] = RawVoxel(0);
        let palette = BakedPalette::new(vec![BakedMaterial::default()], true);
        let surface = bake_model(&surface_grid, &palette, &VoxBakeSettings::default()).unwrap();
        let atlas = surface.surface.expect("opaque voxel surface");
        assert_eq!(atlas.mesh.positions.len(), 24);
        assert_eq!(atlas.mesh.indices.len(), 36);
        assert!(surface.volume.is_none());

        let cloud_palette = BakedPalette::new(
            vec![BakedMaterial {
                density: 0.5,
                ..Default::default()
            }],
            true,
        );
        let cloud = bake_model(&surface_grid, &cloud_palette, &VoxBakeSettings::default()).unwrap();
        assert!(cloud.surface.is_none());
        assert_eq!(cloud.volume.unwrap().densities, vec![0.5]);
    }
}
