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
    load_voxel_scene(app, filename)
}

pub(crate) fn load_voxel_scene(app: &App, filename: &'static str) -> Handle<WorldAsset> {
    let assets = app.world().resource::<AssetServer>();
    bevy::tasks::block_on(assets.load_builder().load_untyped_async(filename))
        .expect(format!("Loaded {filename}").as_str())
        .typed::<WorldAsset>()
}

pub(crate) fn setup_app(app: &mut App) {
    setup_app_with_settings(
        app,
        VoxLoaderSettings {
            retain_voxel_data: true,
            ..Default::default()
        },
    );
}

pub(crate) fn setup_app_with_settings(app: &mut App, settings: VoxLoaderSettings) {
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        WorldSerializationPlugin::default(),
        MeshPlugin,
        MaterialPlugin::<StandardMaterial>::default(),
        VoxScenePlugin {
            global_settings: Some(settings),
        },
    ))
    .init_asset::<Image>();
}
