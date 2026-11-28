use bevy::{
    MinimalPlugins,
    app::App,
    asset::{AssetApp, AssetPlugin, AssetServer, Handle},
    image::Image,
    mesh::MeshPlugin,
    pbr::{MaterialPlugin, StandardMaterial},
    world_serialization::{WorldAsset, WorldSerializationPlugin},
};

use crate::{VoxLoaderSettings, VoxScenePlugin};

pub(crate) fn setup_and_load_voxel_scene(
    app: &mut App,
    filename: &'static str,
) -> Handle<WorldAsset> {
    setup_app(app);
    load_voxel_scene(
        app,
        filename,
        VoxLoaderSettings {
            retain_voxel_data: true,
            ..Default::default()
        },
    )
}

pub(crate) fn load_voxel_scene(
    app: &App,
    filename: &'static str,
    settings: VoxLoaderSettings,
) -> Handle<WorldAsset> {
    let assets = app.world().resource::<AssetServer>();
    let builder = assets
        .load_builder()
        .with_settings(move |current: &mut VoxLoaderSettings| *current = settings.clone());
    bevy::tasks::block_on(builder.load_untyped_async(filename))
        .unwrap_or_else(|error| panic!("Failed to load {filename}: {error}"))
        .typed::<WorldAsset>()
}

pub(crate) fn setup_app(app: &mut App) {
    #[cfg(feature = "solari")]
    app.add_plugins(bevy::camera::visibility::VisibilityPlugin);
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        WorldSerializationPlugin::default(),
        MeshPlugin,
        MaterialPlugin::<StandardMaterial>::default(),
        VoxScenePlugin,
    ))
    .init_asset::<Image>();
}
