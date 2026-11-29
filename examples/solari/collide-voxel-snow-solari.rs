use std::time::Duration;

use bevy::{
    anti_alias::taa::TemporalAntiAliasing, asset::{AssetApp, io::AssetSourceBuilder}, camera::CameraMainTextureUsages, core_pipeline::tonemapping::Tonemapping, light::{Atmosphere, AtmosphereEnvironmentMapLight, SunDisk, atmosphere::ScatteringMedium}, pbr::AtmosphereSettings, post_process::{
        bloom::Bloom,
        dof::{DepthOfField, DepthOfFieldMode},
        effect_stack::ChromaticAberration,
    }, prelude::*, render::{render_resource::TextureUsages, view::NoIndirectDrawing}, solari::{SolariPlugins, prelude::SolariLighting}, time::common_conditions::on_timer, world_serialization::WorldInstanceReady,
};
use bevy_vox_scene::{
    VoxLoaderSettings, VoxScenePlugin, Voxel, VoxelChunks, VoxelInstanceReady, VoxelModel,
    VoxelModelAssets, VoxelModelSource, VoxelRegion, VoxelRegionMode,
};
use rand::Rng;
#[path = "../shared/mod.rs"]
mod shared;
use shared::{PanOrbitCamera, PanOrbitCameraPlugin};
use vox_bake::VoxelMesher;

#[derive(States, Debug, Clone, Default, Hash, Eq, PartialEq)]
enum AppState {
    #[default]
    Loading,
    Ready,
}

// When a snowflake lands on the scenery, it is added to scenery's voxel data, so that snow gradually builds up
fn main() {
    // Making this frequency not cleanly divisible by the snowflake speed ensures that expensive collisions
    // don't all happen on the same frame
    let snow_spawn_freq = Duration::from_secs_f32(0.213);
    App::new()
        // Give the snowflake its own asset identity so it can use the same
        // source file with single-mesh settings.
        .register_asset_source(
            "snowflake",
            AssetSourceBuilder::platform_default("assets", None),
        )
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
                spawn_snow.run_if(on_timer(snow_spawn_freq)),
                update_snow,
                focus_camera,
            )
                .run_if(in_state(AppState::Ready)),
        )
        .init_state::<AppState>()
        .run();
}

#[derive(Resource)]
struct Scenes {
    snowflake: Handle<Mesh>,
    voxel_material: Handle<StandardMaterial>,
}

fn setup(
    mut commands: Commands,
    assets: Res<AssetServer>,
    mut scattering_mediums: ResMut<Assets<ScatteringMedium>>,
) {
    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(15.0, 40.0, 90.0).looking_at(Vec3::ZERO, Vec3::Y),
        Tonemapping::BlenderFilmic,
        AtmosphereSettings::default(),
        PanOrbitCamera::default(),
        Bloom::ANAMORPHIC,
        AtmosphereEnvironmentMapLight::default(),
        // DepthOfField {
        //     mode: DepthOfFieldMode::Bokeh,
        //     focal_distance: 8.,
        //     aperture_f_stops: 0.006,
        //     ..default()
        // },
        ChromaticAberration {
            intensity: 0.02,
            ..default()
        },
        CameraMainTextureUsages::default().with(TextureUsages::STORAGE_BINDING),
        Msaa::Off,
        TemporalAntiAliasing::default(),
        SolariLighting::default(),
        NoIndirectDrawing,
    ));
    commands.spawn(Atmosphere::earth(
        scattering_mediums.add(ScatteringMedium::default()),
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: light_consts::lux::CLEAR_SUNRISE,
            shadow_maps_enabled: false,
            ..default()
        },
        SunDisk::EARTH,
        Transform::IDENTITY.looking_to(Vec3::new(0., -1., 0.85), Vec3::Y),
    ));
    // Scope the observer to the workstation scene so it skips the flakes.
    let scene_handle = assets
        .load_builder()
        .with_settings(|settings: &mut VoxLoaderSettings| {
            settings.voxel_chunks = Some(VoxelChunks::Editable(16));
            settings.solari = true;
            settings.emission_strength = 100_000.0;
            settings.mesher = VoxelMesher::Beveled;
        })
        .load("study.vox#workstation");
    commands
        .spawn(WorldAssetRoot(scene_handle))
        .observe(identify_scenery)
        .observe(
            |_trigger: On<WorldInstanceReady>, mut app_state: ResMut<NextState<AppState>>| {
                app_state.set(AppState::Ready);
            },
        );
    commands.insert_resource(Scenes {
        snowflake: assets
            .load_builder()
            .with_settings(snowflake_settings)
            .load("snowflake://study.vox#snowflake@mesh"),
        voxel_material: assets
            .load_builder()
            .with_settings(snowflake_settings)
            .load("snowflake://study.vox#snowflake@material"),
    });
}

fn snowflake_settings(settings: &mut VoxLoaderSettings) {
    settings.solari = true;
    settings.emission_strength = 50_000.0;
    settings.mesher = VoxelMesher::Beveled;
}

/// Mark the workstation's voxel model roots as scenery and focus on the screen.
fn identify_scenery(trigger: On<VoxelInstanceReady>, mut commands: Commands) {
    let Some(name) = &trigger.model_name else {
        return;
    };
    match name.as_str() {
        "snowflake" => panic!(
            "This should never be executed, because this observer is scoped to the 'workstation' scene graph"
        ),
        "workstation/computer" => {
            // Focus on the computer screen by suppling the local voxel coordinates of the center of the screen
            commands
                .entity(trigger.instance)
                .insert(FocalPoint(Vec3::new(0., 0., 9.)));
        }
        _ => {}
    }
    commands.entity(trigger.instance).insert(Scenery);
}

/// A snowflake with an angular velocity represented by a [`Quat`]
#[derive(Component)]
struct Snowflake(Quat);

/// Something solid that the snow can settle on
#[derive(Component)]
struct Scenery;

/// Focal point for the camera to focus on
#[derive(Component)]
struct FocalPoint(Vec3);

#[derive(EntityEvent)]
struct SnowflakeCollision {
    /// The snowflake that has collided with the scenery
    #[event_target]
    snowflake: Entity,
    /// The scenery that the snowflake has collided with
    colidee: Entity,
    /// The voxel coordinates of the point of collision, in the local voxel space of the colidee
    point: IVec3,
}

fn spawn_snow(mut commands: Commands, scenes: Res<Scenes>) {
    let mut rng = rand::rng();
    let position = Vec3::new(
        rng.random_range(-30.0..30.0),
        80.0,
        rng.random_range(-20.0..20.0),
    )
    .round()
        + Vec3::splat(0.5);
    let rotation_axis = Vec3::new(
        rng.random_range(-0.5..0.5),
        1.0,
        rng.random_range(-0.5..0.5),
    )
    .normalize();
    let angular_velocity = Quat::from_axis_angle(rotation_axis, 0.01);
    commands
        .spawn((
            Name::new("snowflake"),
            Snowflake(angular_velocity),
            Mesh3d(scenes.snowflake.clone()),
            MeshMaterial3d::<StandardMaterial>(scenes.voxel_material.clone()),
            Transform::from_translation(position),
        ))
        .observe(on_flake_collision);
}

fn update_snow(
    mut commands: Commands,
    mut snowflakes: Query<(Entity, &Snowflake, &mut Transform), Without<Scenery>>,
    scenery: Query<
        (Entity, &GlobalTransform, &VoxelModelSource),
        (With<Scenery>, Without<Snowflake>),
    >,
    models: Res<Assets<VoxelModel>>,
) {
    for (snowflake, snowflake_angular_vel, mut snowflake_xform) in snowflakes.iter_mut() {
        let old_ypos = snowflake_xform.translation.y;
        snowflake_xform.translation.y -= 0.1;
        snowflake_xform.rotation *= snowflake_angular_vel.0;
        // don't check collisions unless crossing boundary to next voxel
        if old_ypos.trunc() == snowflake_xform.translation.y.trunc() {
            continue;
        }
        for (item, item_xform, item_instance) in scenery.iter() {
            let Some(model) = models.get(&item_instance.0) else {
                continue;
            };
            let vox_pos =
                model.global_point_to_voxel_space(snowflake_xform.translation, item_xform);
            // check whether snowflake has landed on something solid
            let pos_below_snowflake = vox_pos - IVec3::Y;
            let Ok(voxel) = model.get_voxel_at_point(pos_below_snowflake) else {
                continue;
            };
            if voxel == Voxel::EMPTY {
                continue;
            };
            // landed on something solid - trigger a collision event
            commands.trigger(SnowflakeCollision {
                snowflake,
                colidee: item,
                point: vox_pos,
            });
        }
    }
}

fn on_flake_collision(
    collision: On<SnowflakeCollision>,
    mut commands: Commands,
    mut voxel_assets: VoxelModelAssets,
) {
    commands.entity(collision.snowflake).despawn();
    let point = collision.point;
    let flake_radius = 2;
    let radius_squared = flake_radius * flake_radius;
    let flake_region = VoxelRegion {
        origin: point - IVec3::splat(flake_radius),
        size: IVec3::splat(1 + (flake_radius * 2)),
    };
    voxel_assets
        .modify(
            collision.colidee,
            VoxelRegionMode::Box(flake_region),
            move |pos, voxel, model| {
                // a signed distance field for a sphere, but _only_ drawing it on empty cells directly above solid voxels
                if *voxel == Voxel::EMPTY && pos.distance_squared(point) <= radius_squared {
                    if let Ok(voxel_below) = model.get_voxel_at_point(pos - IVec3::Y) {
                        if voxel_below != Voxel::EMPTY {
                            // draw our snow material
                            return Voxel(234);
                        }
                    }
                }
                // else we return the underlying voxel, unmodified
                voxel.clone()
            },
        )
        .expect("scenery model is remeshable");
}

// Focus the camera on the focal point when the camera is first added and when it moves
fn focus_camera(
    mut camera: Query<(&mut DepthOfField, &GlobalTransform), Changed<Transform>>,
    target: Query<(&GlobalTransform, &FocalPoint)>,
) {
    let Some((target_xform, focal_point)) = target.iter().next() else {
        return;
    };
    let Ok((mut dof, camera_xform)) = camera.single_mut() else {
        return;
    };
    let target_point = target_xform.transform_point(focal_point.0);
    dof.focal_distance = camera_xform.translation().distance(target_point);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        asset::AssetPlugin, mesh::MeshPlugin, pbr::MaterialPlugin,
        world_serialization::WorldSerializationPlugin,
    };

    #[test]
    fn workstation_and_snowflake_use_separate_settings() {
        let mut app = App::new();
        app.register_asset_source(
            "snowflake",
            AssetSourceBuilder::platform_default("assets", None),
        )
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            WorldSerializationPlugin::default(),
            MeshPlugin,
            MaterialPlugin::<StandardMaterial>::default(),
            VoxScenePlugin,
        ))
        .init_asset::<Image>();

        let server = app.world().resource::<AssetServer>();
        let workstation = bevy::tasks::block_on(
            server
                .load_builder()
                .with_settings(|settings: &mut VoxLoaderSettings| {
                    settings.voxel_chunks = Some(VoxelChunks::Editable(16));
                    settings.texture_mode = VoxelTextureMode::Palette;
                })
                .load_untyped_async("study.vox#workstation"),
        )
        .unwrap()
        .typed::<WorldAsset>();
        let flake = bevy::tasks::block_on(
            server
                .load_builder()
                .with_settings(snowflake_settings)
                .load_untyped_async("snowflake://study.vox#snowflake@mesh"),
        )
        .unwrap()
        .typed::<Mesh>();
        let material = bevy::tasks::block_on(
            server
                .load_builder()
                .with_settings(snowflake_settings)
                .load_untyped_async("snowflake://study.vox#snowflake@material"),
        )
        .unwrap()
        .typed::<StandardMaterial>();
        app.update();
        let world = app.world();
        assert!(
            world
                .resource::<Assets<WorldAsset>>()
                .contains(&workstation)
        );
        assert!(world.resource::<Assets<Mesh>>().contains(&flake));
        assert!(
            world
                .resource::<Assets<StandardMaterial>>()
                .contains(&material)
        );
    }
}
