#[cfg(not(all(feature = "webgl2", target_arch = "wasm32")))]
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::{
    asset::LoadBuilder,
    camera::CameraMainTextureUsages,
    color::LinearRgba,
    core_pipeline::tonemapping::Tonemapping,
    input::keyboard::KeyboardInput,
    mesh::Indices,
    pbr::{ScreenSpaceTransmission, ScreenSpaceTransmissionQuality},
    post_process::bloom::Bloom,
    prelude::*,
    render::render_resource::TextureUsages,
    solari::{SolariPlugins, prelude::SolariLighting, scene::RaytracingMesh3d},
    world_serialization::WorldInstanceReady,
};
use bevy_vox_scene::{VoxLoaderSettings, VoxScenePlugin};
use rand::Rng;
use std::f32::consts::PI;
mod shared;
use shared::{PanOrbitCamera, PanOrbitCameraPlugin};

/// Uses an observer triggered by `VoxelModelInstance` being added to add extra components into the scene graph.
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
        ScreenSpaceTransmission {
            steps: 1,
            quality: ScreenSpaceTransmissionQuality::High,
        },
        Transform::from_xyz(0.0, 1.5, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
        Tonemapping::BlenderFilmic,
        PanOrbitCamera::default(),
        Bloom {
            intensity: 0.3,
            ..default()
        },
        TemporalAntiAliasing::default(),
        // Msaa::Off and CameraMainTextureUsages with STORAGE_BINDING are required for Solari
        CameraMainTextureUsages::default().with(TextureUsages::STORAGE_BINDING),
        Msaa::Off,
        SolariLighting::default(),
    ));
    let asset = assets
        .load_builder()
        .with_settings(|settings: &mut VoxLoaderSettings| {
            settings.emission_strength = 250_000.0;
        })
        .load("study.vox#tank"); // "tank" is the name of the group containing the glass walls, the body of water, the scenery in the tank and the fish
    commands
        .spawn((
            WorldAssetRoot(asset),
            Transform::from_scale(Vec3::splat(0.05)),
        ))
        .observe(add_raytracing_meshes_on_scene_load);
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

fn add_raytracing_meshes_on_scene_load(
    scene_ready: On<WorldInstanceReady>,
    children: Query<&Children>,
    mesh_query: Query<&Mesh3d>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut commands: Commands,
) {
    for descendant in children.iter_descendants(scene_ready.entity) {
        if let Ok((Mesh3d(mesh_handle))) =
            mesh_query.get(descendant)
        {
            // Add raytracing mesh component
            commands
                .entity(descendant)
                .insert(RaytracingMesh3d(mesh_handle.clone()));

            // Ensure meshes are Solari compatible
            let mut mesh = meshes.get_mut(mesh_handle).unwrap();
            if !mesh.contains_attribute(Mesh::ATTRIBUTE_UV_0) {
                let vertex_count = mesh.count_vertices();
                mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0]; vertex_count]);
                mesh.insert_attribute(
                    Mesh::ATTRIBUTE_TANGENT,
                    vec![[0.0, 0.0, 0.0, 0.0]; vertex_count],
                );
            }
            if !mesh.contains_attribute(Mesh::ATTRIBUTE_TANGENT) {
                mesh.generate_tangents().unwrap();
            }
            if mesh.contains_attribute(Mesh::ATTRIBUTE_UV_1) {
                mesh.remove_attribute(Mesh::ATTRIBUTE_UV_1);
            }
            if let Some(indices) = mesh.indices_mut()
                && let Indices::U16(_) = indices
            {
                *indices = Indices::U32(indices.iter().map(|i| i as u32).collect());
            }
        }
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
