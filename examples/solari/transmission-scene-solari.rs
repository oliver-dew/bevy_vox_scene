use bevy::{
    anti_alias::taa::TemporalAntiAliasing,
    camera::CameraMainTextureUsages,
    core_pipeline::tonemapping::Tonemapping,
    light::{FogVolume, VolumetricFog, VolumetricLight},
    pbr::{ScreenSpaceTransmission, ScreenSpaceTransmissionQuality},
    post_process::bloom::Bloom,
    prelude::*,
    render::render_resource::TextureUsages,
    solari::{SolariPlugins, prelude::SolariLighting},
};
use bevy_vox_scene::{VoxLoaderSettings, VoxScenePlugin};
#[path = "../shared/mod.rs"]
mod shared;
use shared::{PanOrbitCamera, PanOrbitCameraPlugin};
use vox_bake::VoxelMesher;

/// A scene with transmission and volumetric fog, rendered with solari.
///
/// Just 3 steps to setup solari, commented in the code below:
/// 1. Add [`SolariPlugins`]
/// 2. Add [`SolariLighting`] and related components to the camera
/// 3. Enable [`VoxLoaderSettings::solari`]
fn main() {
    App::new()
        .add_plugins((
            DefaultPlugins,
            SolariPlugins, // 1. Add SolariPlugins
            PanOrbitCameraPlugin,
            VoxScenePlugin,
        ))
        .add_systems(Startup, setup)
        .run();
}

fn setup(mut commands: Commands, assets: Res<AssetServer>) {
    commands.spawn((
        Camera3d::default(),
        ScreenSpaceTransmission {
            steps: 1,
            quality: ScreenSpaceTransmissionQuality::High,
        },
        Transform::from_xyz(8.0, 1.5, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
        Tonemapping::BlenderFilmic,
        PanOrbitCamera::default(),
        Bloom {
            intensity: 0.3,
            ..default()
        },
        EnvironmentMapLight {
            diffuse_map: assets.load("pisa_diffuse.ktx2"),
            specular_map: assets.load("pisa_specular.ktx2"),
            intensity: 500.0,
            ..default()
        },
        VolumetricFog {
            ambient_intensity: 0.0,
            ..default()
        },
        // 2. Add SolariLighting and related components to the camera
        CameraMainTextureUsages::default().with(TextureUsages::STORAGE_BINDING),
        Msaa::Off,
        TemporalAntiAliasing::default(),
        SolariLighting::default(),
    ));

    commands.spawn((
        DirectionalLight {
            illuminance: 5000.0,
            shadow_maps_enabled: false,
            ..Default::default()
        },
        Transform::IDENTITY.looking_to(Vec3::new(2.5, -1., 0.85), Vec3::Y),
        VolumetricLight,
    ));

    commands.spawn((
        FogVolume::default(),
        Transform::from_scale(Vec3::splat(30.0)),
    ));

    commands.spawn(WorldAssetRoot(
        assets
            .load_builder()
            .with_settings(|settings: &mut VoxLoaderSettings| {
                settings.voxel_size = 0.05;
                settings.mesher = VoxelMesher::Beveled;
                // 3. Enable solari in VoxLoaderSettings
                settings.solari = true;
                settings.emission_strength = 50_000.0;
            })
            .load("study.vox"),
    ));
}
