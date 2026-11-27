# Chunked CPU remeshing

## Static render chunks

Set `VoxLoaderSettings::voxel_chunks` to `Some(VoxelChunks::Static(16))` for
static VOX assets or `Some(VoxelChunks::Editable(16))` for editable VOX assets.
The edge length in voxels must be positive. By default, `None` uses a single
mesh. Generated models created with `create_scene` opt into static chunking
through `VoxelSceneSettings::chunk_size`.

The static path bakes each chunk with a visibility halo and places its
mesh on a child of the logical model instance. Palette chunks share one
material across the model. Packed chunks have their own atlases. Clouds keep
their model-wide density texture, and surface materials use model-wide average
IOR. Packed AO samples neighbouring chunks through an AO-depth halo. Beveled chunks also copy neighbouring face sources and give each shared contour a single owner.

Static chunks support retained voxel queries. Generated models can opt into
editable chunks through `VoxelSceneAssets::create_editable_chunked_scene`.
This path supports greedy and beveled Palette and Packed meshing with optional packed AO, including glass and cloud materials. Packed chunks have their own atlases and reject edits whose atlases cannot be packed. It applies
edits and bakes dirty chunks synchronously, then publishes mesh children in
`PostUpdate`. The picking example freezes its pick surface for each brush stroke.
The async worker design below is a later phase.

## Scope

A brush stroke in `examples/picking.rs` changes a small box, but `VoxelModelAssets::modify` clones the whole voxel buffer and rebakes the model. Chunking makes the mesh work proportional to the region affected by the edit. Start with an opt-in path for retained, opaque models using `VoxelTextureMode::Palette` and `VoxelMesher::Greedy`. Integrate the generated canvas in the picking example first. The existing single-mesh path continues to serve other settings and offline baking.

## Keep the voxel grid, split the meshes

Keep one authoritative `VoxelGrid` per `VoxelModel`. Edits and neighbour queries use model coordinates, and instances of the same model still share edits. Divide the logical, unpadded extent into a regular grid of chunks, initially 32 voxels per axis. Clip the last chunk on each axis to the model bounds. A 256³ canvas has 512 possible chunks, so store mesh data and spawn render children only for chunks with visible faces.

For each chunk, copy its interior and halo from the model into a temporary buffer. One voxel of halo is enough for face visibility. Packed AO extends it to the active sampling depth. Reuse the current visibility classifier and greedy mesher with scan bounds restricted to the chunk. Only the chunk interior can emit faces. A neighbour in the halo can hide a face at a chunk boundary, so adjacent solid chunks produce no internal faces. Greedy rectangles end at chunk boundaries, which can increase quad count on large flat surfaces.

Treat coordinates beyond the model as empty when `mesh_outer_faces` is enabled. If supporting the disabled setting in the first implementation, intersect each chunk's emitting region with the model-wide interior before adding the halo. The current CPU mesher skips the entire outermost voxel layer in that mode. Applying this rule at each chunk boundary would incorrectly remove faces inside the model.

Reuse the existing quad geometry and palette UV helpers. Generate vertices relative to the chunk origin and place the render child at that origin in model-local units. Apply the original model-wide `mesh_offset` and voxel size consistently across all children. Give each child bounds derived from its mesh, so frustum culling can skip individual chunks.

## Edit and invalidate

1. Clamp the region using the same rules as `modify`. Evaluate the closure against the original grid and collect only changed cells as a patch. Apply the patch after all closure calls finish, so neighbour queries during an edit see a consistent snapshot.
2. Mark the owning chunk of each changed cell dirty. If the cell touches a chunk boundary, also mark the face-adjacent chunk across that boundary. A cell at a chunk corner can dirty up to three neighbours in addition to its own chunk. Greedy visibility only reads the six face neighbours, so diagonal chunks require no invalidation. Ignore neighbours outside the model and deduplicate dirty keys across the stroke.
3. Copy only dirty chunk interiors and halos for a mesh job. Classify and bake them on Bevy's `AsyncComputeTaskPool`. Send owned CPU mesh buffers back to the main world and update Bevy assets there. Allow one job per model in flight initially, and accumulate later edits into the pending dirty set while it runs.
4. Publish the affected meshes together so both sides of a changed boundary switch in the same update. Track a revision per dirty chunk, including invalidations caused by halo changes. If a later edit invalidates any chunk in an in-flight batch, discard that batch and put all its keys back into the pending set. Unrelated edits can accumulate without invalidating it. Keep the previous meshes visible until publication and drop results for models that have since been removed.

Make the async contract explicit. The voxel grid changes when an edit is accepted, and render meshes catch up when a batch is published. New edits query the latest accepted grid. Expose submission and completion separately from the existing synchronous `modify` contract.

## Bevy assets and picking

Keep the retained model and palette handles at the instance root. Track shared mesh handles per model and chunk key. Give each instance its own render children that reference those shared handles. Update a chunk's mesh in place while it has visible faces. Spawn or remove its children on empty-to-visible and visible-to-empty transitions, including the first or last visible chunk in a model. Refresh the child bounds after a mesh replacement.

Use one shared palette material for the opaque model. Build it from the palette and keep it across remeshes. The current material builder can fold channels to constants based on the palette indices used by a mesh. A persistent shared material needs textures for channels that vary across the supported palette entries, including colours that an edit can introduce later. Preserve the current palette sampling and material channel encoding.

Have each pickable chunk child resolve to its owning model instance. Convert world hits with the root transform so brush positions remain in model coordinates. Keep the picking example's stable stroke surface by snapshotting the relevant pickable meshes for the stroke, then release those snapshots on mouse-up. Keep pending brush edits independent of the picking proxy lifetime.

## Rollout and verification

1. Extract a pure chunk bake function and compare its output to the whole-model mesher. Expand quads to unit faces and compare position, outward direction, and palette index. Cover solid and empty chunks, partial edge chunks, offsets, and edits on boundaries, edges, and corners.
2. Add opt-in chunked render children and edit invalidation for the picking canvas. Test no-op edits, chunk creation and removal, transformed and shared instances, and the set of chunks dirtied by a brush stroke.
3. Add async batching and test an edit arriving while a seam update is in flight. Confirm both sides publish together, later edits survive, and stale jobs cannot overwrite newer state.
4. Compare chunk edges of 16, 32, and 64 voxels on the 256³ canvas. Measure edit-to-visible latency, main-thread frame time, dirty chunks per edit, and rendered draw and quad counts. Compare against whole-model CPU remeshing with the same palette and greedy settings. Choose the default chunk size after measuring both a drag across a surface and a stroke across chunk boundaries.

Packed AO expands the invalidation radius when occupancy changes. Beveled meshes also invalidate diagonal neighbours because boundary contours can reference their materials. Editable palette chunks already track model-wide average IOR and cloud density as voxels change.
