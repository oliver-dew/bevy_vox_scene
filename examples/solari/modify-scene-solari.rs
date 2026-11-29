use bevy::{
    anti_alias::taa::TemporalAntiAliasing, camera::CameraMainTextureUsages, color::LinearRgba, core_pipeline::tonemapping::Tonemapping, input::keyboard::KeyboardInput, pbr::{ScreenSpaceTransmission, ScreenSpaceTransmissionQuality}, post_process::bloom::Bloom, prelude::*, render::render_resource::TextureUsages, solari::{SolariPlugins, prelude::SolariLighting},
};
use bevy_vox_scene::{VoxLoaderSettings, VoxScenePlugin};
use rand::Rng;
use std::f32::consts::PI;
#[path = "../shared/mod.rs"]
mod shared;
use shared::{PanOrbitCamera, PanOrbitCameraPlugin};

/// Demonstrates loading voxel meshes prepared for Solari.
/// Press any key to toggle the fish tank black-light on and off
fn main() {
    App::new()
        .add_plugins((
            DefaultPlugins,
            SolariPlugins,
            PanOrbitCameraPlugin,
            VoxScenePlugin,
        ))
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (
                toggle_black_light.run_if(on_message::<KeyboardInput>),
                swim_fish,
            ),
        )
        .run();
}

// Systems

fn setup(mut commands: Commands, assets: Res<AssetServer>) {
    commands.spawn((
        Camera3d::default(),
        Camera {
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        // Solari doesn't support refraction yet, so transmission is still screen space
        ScreenSpaceTransmission {
            steps: 1,
            quality: ScreenSpaceTransmissionQuality::High,
        },
        Transform::from_xyz(0.0, 1.5, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
        Tonemapping::BlenderFilmic,
        PanOrbitCamera::default(),
        Bloom::ANAMORPHIC,
        CameraMainTextureUsages::default().with(TextureUsages::STORAGE_BINDING),
        Msaa::Off,
        TemporalAntiAliasing::default(),
        SolariLighting::default(),
    ));
    let asset = assets
        .load_builder()
        .with_settings(|settings: &mut VoxLoaderSettings| {
            // 3. Enable solari in VoxLoaderSettings
            settings.solari = true;
            // solari requires brighter than usual emission:
            settings.emission_strength = 50_000.0;
        })
        .load("study.vox#tank"); // "tank" is the name of the group containing the glass walls, the body of water, the scenery in the tank and the fish
    commands.spawn((
        WorldAssetRoot(asset),
        Transform::from_scale(Vec3::splat(0.05)),
    ));
    commands.add_observer(on_spawn_voxel_instance);
}

// Will run against every named child entity that gets spawned in the scene
fn on_spawn_voxel_instance(
    trigger: On<Add<Name>>,
    model_query: Query<&Name>,
    mut commands: Commands,
) {
    let mut entity_commands = commands.entity(trigger.entity);
    let name = model_query.get(trigger.entity).unwrap().as_str();
    match name {
        "tank/black-light" => {
            entity_commands.insert(BlackLight);
        }
        "tank/goldfish" | "tank/tetra" => {
            // Make fish go brrrrr
            let mut rng = rand::rng(); // random speed
            entity_commands.insert(Fish(rng.random_range(5.0..10.0)));
        }
        _ => {}
    }
}

fn toggle_black_light(
    keys: Res<ButtonInput<KeyCode>>,
    material_handle: Single<&MeshMaterial3d<StandardMaterial>, With<BlackLight>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut cached_emissive: Local<Option<LinearRgba>>,
) {
    if keys.get_just_pressed().next().is_none() {
        return;
    };
    let Some(mut material) = materials.get_mut(&material_handle.0) else {
        return;
    };
    // Because the blacklight model consists of a single emissive voxel material, its emissive property is represented as a single color,
    // not a texture. To toggle the light off and on, we can remove the color (caching it in the Local resource) and restore it.
    if let Some(cached) = *cached_emissive {
        material.emissive = cached;
        *cached_emissive = None;
    } else {
        *cached_emissive = Some(material.emissive);
        material.emissive = LinearRgba::BLACK;
    }
}

fn swim_fish(mut query: Query<(&mut Transform, &Fish)>, time: Res<Time>) {
    let tank_half_extents = Vec3::new(29.0, 20.0, 25.0);
    for (mut transform, fish) in query.iter_mut() {
        let x_direction = transform.forward().dot(Vec3::X);
        if (x_direction < -0.5 && transform.translation.x < -tank_half_extents.x)
            || (x_direction > 0.5 && transform.translation.x > tank_half_extents.x)
        {
            // change direction at tank edges
            transform.rotate_axis(Dir3::Y, PI);
        }
        // slow down when near the edge
        let slow_down = 1.0
            - ((transform.translation.x.abs() - (tank_half_extents.x - 4.2)) / 5.0).clamp(0.0, 1.0);
        let forward = transform.forward();
        transform.translation += forward.as_vec3() * (time.delta_secs() * fish.0 * slow_down);
        // make them weave up and down
        transform.translation.y = (transform.translation.x * 0.1).sin() * 6.0;
    }
}

// Components
#[derive(Component)]
struct Fish(f32);

#[derive(Component)]
struct BlackLight;
