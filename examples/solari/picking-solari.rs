use std::num::NonZeroU32;

use bevy::{
    camera::{CameraMainTextureUsages, primitives::Aabb},
    color::palettes::tailwind,
    picking::{PickingSystems, mesh_picking::ray_cast::SimplifiedMesh},
    platform::time::Instant,
    post_process::bloom::Bloom,
    prelude::*,
    render::{render_resource::TextureUsages, view::NoIndirectDrawing},
    solari::{SolariPlugins, prelude::SolariLighting},
};
use bevy_vox_scene::{
    SDF, VoxBakeSettings, VoxScenePlugin, Voxel, VoxelElement, VoxelModelAssets,
    VoxelModelInstance, VoxelPalette, VoxelRegion, VoxelRegionMode, VoxelSceneAssets,
    VoxelSceneSettings,
};
#[path = "../shared/mod.rs"]
mod shared;
use shared::{PanOrbitCamera, PanOrbitCameraPlugin};
use vox_bake::{AmbientOcclusionSettings, TexturePackSettings, VoxelMesher, VoxelTextureMode};

const VOXEL_SIZE: f32 = 0.1;
const BRUSH_RADIUS: i32 = 4;

#[derive(Resource, Default)]
struct VoxelStroke {
    button: Option<PointerButton>,
    entity: Option<Entity>,
    last_voxel: Option<IVec3>,
    snapshot: Vec<Entity>,
    timings: StrokeTimings,
}

#[derive(Default)]
struct StrokeTimings {
    edit_ms: Vec<f64>,
    frame_ms: Vec<f64>,
    failed_edits: usize,
    saw_first_frame: bool,
}

fn summarize_ms(samples: &mut [f64]) -> String {
    if samples.is_empty() {
        return "no samples".into();
    }
    samples.sort_unstable_by(f64::total_cmp);
    let count = samples.len();
    let average = samples.iter().sum::<f64>() / count as f64;
    let p95 = samples[(count * 95).div_ceil(100) - 1];
    let max = samples[count - 1];
    format!("{average:.2} ms avg, {p95:.2} ms p95, {max:.2} ms max")
}

#[derive(Resource)]
struct CanvasSettings {
    chunk_size: NonZeroU32,
    mesher: VoxelMesher,
}

impl Default for CanvasSettings {
    fn default() -> Self {
        Self {
            chunk_size: NonZeroU32::new(16).unwrap(),
            mesher: VoxelMesher::Greedy,
        }
    }
}

#[derive(Component)]
struct StrokeSnapshot;

fn main() -> Result<(), String> {
    let mut settings = CanvasSettings::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--chunk-size" => {
                settings.chunk_size = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or("--chunk-size needs a positive integer")?;
            }
            "--beveled" => settings.mesher = VoxelMesher::Beveled,
            _ => return Err("usage: picking [--chunk-size VOXELS] [--beveled]".into()),
        }
    }

    App::new()
        .add_plugins((
            DefaultPlugins,
            MeshPickingPlugin,
            SolariPlugins,
            VoxScenePlugin,
            PanOrbitCameraPlugin,
        ))
        .insert_resource(MeshPickingSettings {
            require_markers: true,
            ray_cast_visibility: RayCastVisibility::Any,
        })
        .insert_resource(settings)
        .init_resource::<VoxelStroke>()
        .add_systems(Startup, (spawn_camera, spawn_voxels))
        .add_systems(
            PreUpdate,
            sync_canvas_pickability.before(PickingSystems::Backend),
        )
        .add_systems(Last, finish_voxel_stroke)
        .run();
    Ok(())
}

fn spawn_camera(mut commands: Commands) {
    commands.spawn((
        Camera3d::default(),
        PanOrbitCamera::default(),
        MeshPickingCamera,
        Bloom::ANAMORPHIC,
        CameraMainTextureUsages::default().with(TextureUsages::STORAGE_BINDING),
        Msaa::Off,
        SolariLighting::default(),
        Transform::from_xyz(2.0, 14.0, 16.0).looking_at(Vec3::ZERO, Vec3::Y),
        NoIndirectDrawing,
    ));

    commands.spawn((
        DirectionalLight {
            illuminance: 12_000.0,
            ..default()
        },
        Transform::IDENTITY.looking_to(Vec3::new(2.5, -1., 0.85), Vec3::Y),
    ));
}

/// Spawn a pickable sphere that can be painted and erased.
fn spawn_voxels(
    mut commands: Commands,
    mut voxel_assets: VoxelSceneAssets,
    settings: Res<CanvasSettings>,
) {
    let palette = voxel_assets.add_palette(VoxelPalette::new(
        vec![
            VoxelElement {
                color: tailwind::TEAL_600.into(),
                ..default()
            },
            VoxelElement {
                color: tailwind::ROSE_600.into(),
                emission: 50_000.0,
                ..default()
            },
        ],
        true,
    ));
    // The recess gives the baked AO visible inside edges before the first edit.
    let recess_center = Vec3::new(8.0, 53.0, 84.0);
    let recess = SDF::cuboid(Vec3::new(20.0, 22.0, 22.0)).translate(-recess_center);
    let data = SDF::sphere(100.0).subtract(recess).voxelize(
        UVec3::splat(256),
        VoxBakeSettings {
            voxel_size: VOXEL_SIZE,
            mesher: settings.mesher,
            texture_mode: VoxelTextureMode::Packed(TexturePackSettings {
                ambient_occlusion: Some(AmbientOcclusionSettings::default()),
                ..default()
            }),
            ..default()
        },
        Voxel(1),
    );
    let scene = voxel_assets
        .create_editable_chunked_scene_with_settings(
            data,
            palette,
            VoxelSceneSettings {
                retain_voxel_data: true,
                retain_mesh_data: true,
                chunk_size: Some(settings.chunk_size),
                solari: true,
            },
        )
        .expect("voxel scene created");
    commands
        .spawn(WorldAssetRoot(scene))
        .observe(begin_voxel_stroke)
        .observe(continue_voxel_stroke);
}

/// Start a stroke on the sphere.
fn begin_voxel_stroke(
    trigger: On<PointerPress>,
    models: Query<(Entity, &GlobalTransform), With<VoxelModelInstance>>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    meshes: Query<(&Mesh3d, &Transform, &Aabb)>,
    mut commands: Commands,
    mut cameras: Query<&mut PanOrbitCamera>,
    mut stroke: ResMut<VoxelStroke>,
    mut voxel_assets: VoxelModelAssets,
) {
    if stroke.button.is_some() {
        return;
    }
    let hit = trigger.original_event_target();
    let Some((entity, global_xform)) = std::iter::once(hit)
        .chain(parents.iter_ancestors(hit))
        .find_map(|entity| models.get(entity).ok())
    else {
        return;
    };
    let Some(voxel_point) = hit_voxel_point(
        entity,
        trigger.hit.position,
        trigger.hit.normal,
        global_xform,
        &voxel_assets,
    ) else {
        return;
    };
    // Chunk remeshing replaces handles, so retaining them freezes the
    // pick surface without copying vertices or indices.
    for child in children.get(entity).into_iter().flat_map(Children::iter) {
        if let Ok((mesh, transform, bounds)) = meshes.get(child) {
            let snapshot = commands
                .spawn((
                    ChildOf(entity),
                    StrokeSnapshot,
                    SimplifiedMesh(mesh.0.clone()),
                    *transform,
                    *bounds,
                    Visibility::Hidden,
                    Pickable::default(),
                ))
                .id();
            stroke.snapshot.push(snapshot);
        }
    }
    if stroke.snapshot.is_empty() {
        return;
    }
    stroke.button = Some(trigger.button);
    stroke.entity = Some(entity);
    stroke.last_voxel = Some(voxel_point);
    for mut camera in &mut cameras {
        camera.enabled = false;
    }
    paint_voxel_line(
        entity,
        voxel_point,
        voxel_point,
        trigger.button,
        &mut voxel_assets,
        &mut stroke.timings,
    );
}

fn continue_voxel_stroke(
    trigger: On<PointerMove>,
    query: Query<&GlobalTransform, With<VoxelModelInstance>>,
    snapshots: Query<&ChildOf, With<StrokeSnapshot>>,
    mut stroke: ResMut<VoxelStroke>,
    mut voxel_assets: VoxelModelAssets,
) {
    let Some(button) = stroke.button else {
        return;
    };
    let hit = trigger.original_event_target();
    let Some(entity) = stroke.entity else {
        return;
    };
    if snapshots.get(hit).map(ChildOf::parent).ok() != Some(entity) {
        return;
    }
    let Ok(global_xform) = query.get(entity) else {
        return;
    };
    let Some(voxel_point) = hit_voxel_point(
        entity,
        trigger.hit.position,
        trigger.hit.normal,
        global_xform,
        &voxel_assets,
    ) else {
        return;
    };
    let previous = stroke.last_voxel.unwrap_or(voxel_point);
    if previous == voxel_point {
        return;
    }
    paint_voxel_line(
        entity,
        previous,
        voxel_point,
        button,
        &mut voxel_assets,
        &mut stroke.timings,
    );
    stroke.last_voxel = Some(voxel_point);
}

fn sync_canvas_pickability(
    mut commands: Commands,
    stroke: Res<VoxelStroke>,
    models: Query<(), With<VoxelModelInstance>>,
    meshes: Query<(Entity, &ChildOf, Has<Pickable>), With<Mesh3d>>,
) {
    for (mesh, parent, has_marker) in &meshes {
        if !models.contains(parent.parent()) {
            continue;
        }
        // New chunks may appear mid-stroke. They pick only after release.
        let pickable = stroke.entity != Some(parent.parent());
        if pickable && !has_marker {
            commands.entity(mesh).insert(Pickable::default());
        } else if !pickable && has_marker {
            commands.entity(mesh).remove::<Pickable>();
        }
    }
}

fn finish_voxel_stroke(
    mut commands: Commands,
    input: Res<ButtonInput<MouseButton>>,
    time: Res<Time<Real>>,
    settings: Res<CanvasSettings>,
    children: Query<&Children>,
    meshes: Query<(), With<Mesh3d>>,
    mut stroke: ResMut<VoxelStroke>,
    mut cameras: Query<&mut PanOrbitCamera>,
) {
    let Some(button) = stroke.button else {
        return;
    };
    // Bevy measures time between frame starts. Skip the interval before the press.
    if stroke.timings.saw_first_frame && !time.delta().is_zero() {
        stroke
            .timings
            .frame_ms
            .push(time.delta_secs_f64() * 1_000.0);
    }
    stroke.timings.saw_first_frame = true;
    let released = match button {
        PointerButton::Primary => input.just_released(MouseButton::Left),
        PointerButton::Secondary => input.just_released(MouseButton::Right),
        PointerButton::Middle => input.just_released(MouseButton::Middle),
    };
    if !released {
        return;
    }
    let chunks = stroke
        .entity
        .and_then(|entity| children.get(entity).ok())
        .into_iter()
        .flat_map(Children::iter)
        .filter(|&child| meshes.contains(child))
        .count();
    let snapshot_count = stroke.snapshot.len();
    let timings = &mut stroke.timings;
    let edit_count = timings.edit_ms.len();
    let frame_count = timings.frame_ms.len();
    let edit_summary = summarize_ms(&mut timings.edit_ms);
    let frame_summary = summarize_ms(&mut timings.frame_ms);
    info!(
        "{button:?} stroke | {:?} mesher | chunk edge {} voxels | {snapshot_count} → {chunks} surface chunks | \
         brush update wall time ({edit_count} successful, {} failed): {edit_summary} | frame intervals ({frame_count}): {frame_summary}",
        settings.mesher, settings.chunk_size, timings.failed_edits,
    );
    for snapshot in stroke.snapshot.drain(..) {
        commands.entity(snapshot).try_despawn();
    }
    *stroke = default();
    for mut camera in &mut cameras {
        camera.enabled = true;
    }
}

fn hit_voxel_point(
    entity: Entity,
    global_point: Option<Vec3>,
    global_normal: Option<Vec3>,
    global_xform: &GlobalTransform,
    voxel_assets: &VoxelModelAssets,
) -> Option<IVec3> {
    let model = voxel_assets.get_model(entity)?;
    let global_voxel_center = global_point? - (global_normal? * (VOXEL_SIZE * 0.5));
    Some(model.global_point_to_voxel_space(global_voxel_center, global_xform))
}

fn paint_voxel_line(
    entity: Entity,
    start: IVec3,
    end: IVec3,
    button: PointerButton,
    voxel_assets: &mut VoxelModelAssets,
    timings: &mut StrokeTimings,
) {
    let brush = match button {
        PointerButton::Primary => Voxel(2), // draw with the ROSE color we defined above
        PointerButton::Secondary | PointerButton::Middle => Voxel::EMPTY, // eraser
    };
    let radius = IVec3::splat(BRUSH_RADIUS);
    let min = start.min(end) - radius;
    let max = start.max(end) + radius;
    let region = VoxelRegionMode::Box(VoxelRegion {
        origin: min,
        size: max - min + IVec3::ONE,
    });
    let start = start.as_vec3();
    let end = end.as_vec3();
    let brush_radius_squared = (BRUSH_RADIUS * BRUSH_RADIUS) as f32;
    let started = Instant::now();
    let result = voxel_assets.modify(entity, region, move |pos, underlying_vox, _| {
        if point_segment_distance_squared(pos.as_vec3(), start, end) < brush_radius_squared {
            brush.clone()
        } else {
            underlying_vox.clone()
        }
    });
    if let Err(error) = result {
        timings.failed_edits += 1;
        warn!("Could not remesh the canvas: {error}");
    } else {
        timings
            .edit_ms
            .push(started.elapsed().as_secs_f64() * 1_000.0);
    }
}

fn point_segment_distance_squared(point: Vec3, start: Vec3, end: Vec3) -> f32 {
    let segment = end - start;
    let length_squared = segment.length_squared();
    if length_squared == 0.0 {
        return point.distance_squared(start);
    }
    let along_segment = ((point - start).dot(segment) / length_squared).clamp(0.0, 1.0);
    point.distance_squared(start + segment * along_segment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        asset::{AssetApp, AssetPlugin},
        camera::NormalizedRenderTarget,
        ecs::system::SystemState,
        mesh::MeshPlugin,
        pbr::MaterialPlugin,
        picking::{
            backend::HitData,
            pointer::{Location, PointerId},
        },
        transform::TransformPlugin,
        world_serialization::WorldSerializationPlugin,
    };
    use bevy_vox_scene::{VoxelModel, VoxelModelSource};

    #[test]
    fn pressing_a_chunk_paints_and_rebuilds_only_dirty_meshes() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            TransformPlugin,
            WorldSerializationPlugin::default(),
            MeshPlugin,
            MaterialPlugin::<StandardMaterial>::default(),
            VoxScenePlugin,
        ))
        .init_asset::<Image>()
        .init_resource::<CanvasSettings>()
        .init_resource::<VoxelStroke>()
        .init_resource::<ButtonInput<MouseButton>>()
        .add_systems(PreUpdate, sync_canvas_pickability)
        .add_systems(Last, finish_voxel_stroke);
        app.world_mut().register_component::<Window>();

        let grid = SDF::cuboid(Vec3::splat(8.0)).voxelize(
            UVec3::splat(16),
            VoxBakeSettings {
                voxel_size: VOXEL_SIZE,
                texture_mode: VoxelTextureMode::Palette,
                ..default()
            },
            Voxel(1),
        );
        let world = app.world_mut();
        let mut state = SystemState::<VoxelSceneAssets>::new(world);
        let mut assets = state.get_mut(world).unwrap();
        let palette = assets.add_palette(VoxelPalette::from_colors(
            vec![tailwind::TEAL_600.into(), tailwind::ROSE_600.into()],
            true,
        ));
        let scene = assets
            .create_editable_chunked_scene(grid, palette, NonZeroU32::new(4).unwrap(), true)
            .unwrap();
        state.apply(world);
        let scene = world
            .spawn(WorldAssetRoot(scene))
            .observe(begin_voxel_stroke)
            .id();
        app.update();

        let world = app.world_mut();
        let root = world.get::<Children>(scene).unwrap()[0];
        let origin = Vec3::new(2.0, 3.0, 4.0);
        world.entity_mut(root).insert((
            Transform::from_translation(origin),
            GlobalTransform::from_translation(origin),
        ));
        let chunks: Vec<_> = world
            .get::<Children>(root)
            .unwrap()
            .iter()
            .map(|child| {
                (
                    child,
                    world.get::<Mesh3d>(child).unwrap().id(),
                    world.get::<Transform>(child).unwrap().translation,
                )
            })
            .collect();
        let voxel_point = IVec3::new(15, 7, 7);
        let chunk = chunks
            .iter()
            .find(|(_, _, p)| p.x > 0.39 && p.y < 0.0 && p.z < 0.0)
            .unwrap()
            .0;
        let model = world.get::<VoxelModelSource>(root).unwrap().0.clone();
        let local = world
            .resource::<Assets<VoxelModel>>()
            .get(&model)
            .unwrap()
            .voxel_coord_to_local_space(voxel_point);
        world.trigger(PointerPress {
            entity: chunk,
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None {
                        width: 1,
                        height: 1,
                    },
                    position: Vec2::ZERO,
                },
            ),
            button: PointerButton::Primary,
            hit: HitData::new(
                scene,
                1.0,
                Some(origin + local + Vec3::new(VOXEL_SIZE, VOXEL_SIZE * 0.5, VOXEL_SIZE * 0.5)),
                Some(Vec3::X),
            ),
            count: 1,
        });
        assert_eq!(
            world
                .resource::<Assets<VoxelModel>>()
                .get(&model)
                .unwrap()
                .get_voxel_at_point(voxel_point),
            Ok(Voxel(2))
        );
        app.update();
        let world = app.world();
        let changed = chunks
            .iter()
            .filter(|(entity, id, _)| world.get::<Mesh3d>(*entity).unwrap().id() != *id)
            .count();
        assert!(changed > 1 && changed < chunks.len());
        let stroke = world.resource::<VoxelStroke>();
        assert_eq!(stroke.snapshot.len(), chunks.len());
        assert_eq!(stroke.timings.edit_ms.len(), 1);
        assert!(stroke.timings.frame_ms.is_empty());
        assert!(
            chunks
                .iter()
                .all(|(entity, _, _)| world.get::<Pickable>(*entity).is_none())
        );
        for (snapshot, (_, original_mesh, _)) in stroke.snapshot.iter().zip(&chunks) {
            assert_eq!(
                world.get::<SimplifiedMesh>(*snapshot).unwrap().0.id(),
                *original_mesh
            );
        }
        let snapshots = stroke.snapshot.clone();
        let world = app.world_mut();
        let mut ray_state = SystemState::<(MeshRayCast, Query<(), With<Pickable>>)>::new(world);
        let (mut ray_cast, pickable) = ray_state.get(world).unwrap();
        let ray = Ray3d::new(
            origin + local + Vec3::new(2.0, VOXEL_SIZE * 0.5, VOXEL_SIZE * 0.5),
            Dir3::NEG_X,
        );
        let hits = ray_cast.cast_ray(
            ray,
            &MeshRayCastSettings::default()
                .with_visibility(RayCastVisibility::Any)
                .with_filter(&|entity| pickable.contains(entity)),
        );
        assert!(snapshots.contains(&hits.first().unwrap().0));

        let mut input = world.resource_mut::<ButtonInput<MouseButton>>();
        input.press(MouseButton::Left);
        input.release(MouseButton::Left);
        app.update();
        app.update();
        let world = app.world();
        assert!(
            snapshots
                .iter()
                .all(|&entity| world.get_entity(entity).is_err())
        );
        assert!(
            chunks
                .iter()
                .all(|(entity, _, _)| world.get::<Pickable>(*entity).is_some())
        );

        let world = app.world_mut();
        let mut state = SystemState::<VoxelModelAssets>::new(world);
        state
            .get_mut(world)
            .unwrap()
            .modify(root, VoxelRegionMode::All, |_, _, _| Voxel::EMPTY)
            .unwrap();
        app.update();
        assert!(
            app.world()
                .get::<Children>(root)
                .is_none_or(|children| children.is_empty())
        );

        let world = app.world_mut();
        state
            .get_mut(world)
            .unwrap()
            .modify(
                root,
                VoxelRegionMode::Box(VoxelRegion {
                    origin: voxel_point,
                    size: IVec3::ONE,
                }),
                |_, _, _| Voxel(2),
            )
            .unwrap();
        app.update();
        let children = app.world().get::<Children>(root).unwrap();
        assert_eq!(children.len(), 1);
        assert!(app.world().get::<Mesh3d>(children[0]).is_some());
    }
}
