use bevy::{
    asset::RenderAssetUsages,
    mesh::{Indices, Mesh, VertexAttributeValues},
    render::render_resource::PrimitiveTopology,
};
use vox_bake::{BakedMesh, BakedMeshAtlas};

pub(crate) type MeshAtlas = BakedMeshAtlas;

pub(crate) struct RenderBake {
    pub chunked: bool,
    pub meshes: Vec<([f32; 3], MeshAtlas)>,
    pub volume: Option<vox_bake::BakedVolume>,
    pub average_ior: Option<f32>,
    pub share_material: bool,
}

pub(crate) fn bake_render_model(
    grid: &vox_bake::VoxelGrid,
    palette: &vox_bake::BakedPalette,
    settings: &vox_bake::VoxBakeSettings,
    chunk_size: Option<std::num::NonZeroU32>,
) -> Result<RenderBake, vox_bake::BakeError> {
    if let Some(chunk_size) = chunk_size
        && let Some(mut baked) = vox_bake::bake_model_chunks(grid, palette, settings, chunk_size)?
    {
        let share_material = settings.texture_mode == vox_bake::VoxelTextureMode::Palette;
        if share_material {
            let mut used = [false; 256];
            for (_, atlas) in &baked.surfaces {
                for &index in &atlas.used_palette_indices {
                    used[index as usize] = true;
                }
            }
            if let Some((_, atlas)) = baked.surfaces.first_mut() {
                atlas.used_palette_indices = (0..=u8::MAX)
                    .filter(|&index| used[index as usize])
                    .collect();
            }
        }
        return Ok(RenderBake {
            chunked: true,
            meshes: baked.surfaces,
            volume: baked.volume,
            average_ior: baked.average_ior,
            share_material,
        });
    }

    let baked = vox_bake::bake_model(grid, palette, settings)?;
    Ok(RenderBake {
        chunked: false,
        meshes: baked
            .surface
            .into_iter()
            .map(|atlas| ([0.0; 3], atlas))
            .collect(),
        volume: baked.volume,
        average_ior: baked.average_ior,
        share_material: false,
    })
}

pub(crate) fn to_bevy_mesh(mesh: BakedMesh, asset_usage: RenderAssetUsages) -> Mesh {
    let mut bevy_mesh = Mesh::new(PrimitiveTopology::TriangleList, asset_usage);
    bevy_mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        VertexAttributeValues::Float32x3(mesh.positions),
    );
    bevy_mesh.insert_attribute(
        Mesh::ATTRIBUTE_NORMAL,
        VertexAttributeValues::Float32x3(mesh.normals),
    );
    bevy_mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        VertexAttributeValues::Float32x2(mesh.uv0),
    );
    if let Some(uvs) = mesh.uv1 {
        bevy_mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, VertexAttributeValues::Float32x2(uvs));
    }
    bevy_mesh.insert_indices(Indices::U32(mesh.indices));
    bevy_mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bevy_mesh_adapter_preserves_shared_buffers() {
        let baked = BakedMesh {
            positions: vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            uv0: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uv1: Some(vec![[0.25, 0.25], [0.75, 0.25], [0.25, 0.75]]),
            indices: vec![0, 1, 2],
        };
        let mesh = to_bevy_mesh(baked.clone(), RenderAssetUsages::default());

        assert_eq!(
            mesh.attribute(Mesh::ATTRIBUTE_POSITION),
            Some(&VertexAttributeValues::Float32x3(baked.positions))
        );
        assert_eq!(
            mesh.attribute(Mesh::ATTRIBUTE_NORMAL),
            Some(&VertexAttributeValues::Float32x3(baked.normals))
        );
        assert_eq!(
            mesh.attribute(Mesh::ATTRIBUTE_UV_0),
            Some(&VertexAttributeValues::Float32x2(baked.uv0))
        );
        assert_eq!(
            mesh.attribute(Mesh::ATTRIBUTE_UV_1),
            Some(&VertexAttributeValues::Float32x2(baked.uv1.unwrap()))
        );
        assert_eq!(mesh.indices(), Some(&Indices::U32(baked.indices)));
    }
}
