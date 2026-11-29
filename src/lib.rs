#![forbid(missing_docs, unsafe_code)]
#![doc = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))]
//! A plugin for the Bevy engine which allows loading Magica Voxel .vox files as scene graphs.
//!
//!```
//!use bevy::prelude::*;
//!use bevy_vox_scene::VoxScenePlugin;
//!use std::collections::HashSet;
//! # use bevy::{app::AppExit, world_serialization::WorldInstanceReady};
//!
//!fn main() {
//!    App::new()
//!    .add_plugins((
//!        DefaultPlugins,
//!        VoxScenePlugin,
//!    ))
//!    .add_systems(Startup, setup)
//!    .run();
//!}
//!
//!fn setup(
//!    mut commands: Commands,
//!    assets: Res<AssetServer>,
//!) {
//!    // Load an entire scene graph
//!    commands.spawn(WorldAssetRoot(assets.load("study.vox")));
//!
//! #  commands.spawn(WorldAssetRoot(assets.load("study.vox"))).observe(assert_scene_loaded);
//!    // Load a single model using the name assigned to it in MagicaVoxel
//!    commands.spawn(WorldAssetRoot(assets.load("study.vox#workstation/desk")));
//!}
//! # fn assert_scene_loaded(
//! #     ready: On<WorldInstanceReady>,
//! #     children: Query<&Children>,
//! #     query: Query<&Name>,
//! #     mut exit: MessageWriter<AppExit>,
//! # ) {
//! #     let all_names: HashSet<&str> = children
//! #         .iter_descendants(ready.entity)
//! #         .filter_map(|child| query.get(child).map(|n| { n.as_str() } ).ok())
//! #         .collect();
//! #     if all_names.is_empty() { return };
//! #     let expected_names: HashSet<&str> = ["snowflake", "wall-tile", "brick-tile", "floor", "workstation", "workstation/keyboard" , "workstation/desk", "workstation/computer", "stairs", "glass", "tank", "tank/tetra", "tank/black-light", "tank/goldfish", "tank/wall", "tank/water", "tank/scenery"].into();
//! #     assert_eq!(all_names, expected_names, "only in actual: {:?}\nonly in expected: {:?}",
//! #     all_names.difference(&expected_names).collect::<Vec<_>>(),
//! #     expected_names.difference(&all_names).collect::<Vec<_>>());
//! #     exit.write(AppExit::Success);
//! # }
//!```

use bevy::{
    animation::AnimationPlugin,
    app::{App, Plugin},
    asset::AssetApp,
    camera::primitives::Aabb,
};

#[cfg(feature = "export")]
mod export;
mod flipbook_tests;
#[cfg(feature = "solari")]
use bevy::{
    app::PostUpdate, camera::visibility::VisibilitySystems, ecs::schedule::IntoScheduleConfigs,
};

mod load;
mod model;
mod observers;
mod vox_export;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(feature = "export")]
pub use export::{
    ExportError, ExportedGlb, export_vox_to_glb, export_voxel_animation_to_glb,
    export_voxel_model_to_glb,
};
use flipbook::FlipbookPlugin;
pub use flipbook::{FlipbookFrame, FlipbookPlayer, FlipbookRepeatMode};
#[doc(inline)]
use load::VoxSceneLoader;
pub use load::{
    StaticVoxelChunks, VoxLoaderSettings, VoxelChunks, VoxelCloudSource, VoxelLayer,
    VoxelModelInstance, VoxelModelSource, VoxelPaletteSource,
};
#[cfg(any(feature = "generate_voxels", feature = "modify_voxels"))]
pub use model::VoxelModelAssets;
#[cfg(feature = "modify_voxels")]
pub use model::modify::{ModifyVoxelError, VoxelRegion, VoxelRegionMode};
#[cfg(feature = "generate_voxels")]
pub use model::sdf::SDF;
#[cfg(feature = "generate_voxels")]
pub use model::{CreateVoxelSceneError, VoxelSceneAssets, VoxelSceneSettings};
pub use model::{OutOfBoundsError, Voxel, VoxelElement, VoxelModel, VoxelPalette};
pub use observers::VoxelInstanceReady;
pub use vox_bake::VoxWriteError;
pub use vox_bake::{
    AmbientOcclusionSettings, BakedImage, BakedMesh, BakedMeshAtlas, BakedPixelFormat, BakedVolume,
    TextureMipPolicy, TexturePackSettings, UnitOffset, VoxBakeSettings, VoxelMesher,
    VoxelTextureMode,
};
pub use vox_export::{export_voxel_animation_to_vox, export_voxel_model_to_vox};

use crate::model::VoxelMeshAssetUsage;
/// Plugin adding functionality for loading `.vox` files.
///
/// Registers an [`bevy::asset::AssetLoader`] capable of loading `.vox` files as spawnable [`VoxelScene`]s.
#[derive(Default)]
pub struct VoxScenePlugin;

impl Plugin for VoxScenePlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<AnimationPlugin>() {
            app.add_plugins(AnimationPlugin);
        }
        app.add_plugins(FlipbookPlugin)
            .init_asset::<VoxelModel>()
            .init_asset::<VoxelPalette>()
            .register_type::<VoxelLayer>()
            .register_type::<VoxelModelInstance>()
            .register_type::<StaticVoxelChunks>()
            .register_type::<Aabb>()
            .register_type::<VoxelModelSource>()
            .register_type::<VoxelPaletteSource>()
            .register_type::<VoxelCloudSource>()
            .register_type::<VoxelMeshAssetUsage>()
            .register_asset_loader(VoxSceneLoader::default())
            .add_observer(observers::on_voxel_scene_ready);
        #[cfg(feature = "solari")]
        {
            app.register_type::<model::mesh::SolariVoxelMesh>()
                .add_systems(
                    PostUpdate,
                    model::mesh::sync_solari_voxel_meshes
                        .after(VisibilitySystems::VisibilityPropagate),
                );
        }
        #[cfg(feature = "modify_voxels")]
        model::editable_chunks::install(app);
    }
}
