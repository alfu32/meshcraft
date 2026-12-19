//! GPUI desktop shell with a raylib RenderTexture presented as a normal GPUI image.
//!
//! The model/session stays on the GPUI thread. The raylib worker receives immutable scene
//! snapshots and owns its OpenGL context, render target, camera and frame readback.

use std::{
    collections::BTreeMap,
    slice,
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[path = "gpui_workspace_controls.rs"]
mod workspace_controls;

#[path = "gpui_resource_stats.rs"]
mod resource_stats;

#[path = "gpui_annotations.rs"]
mod annotations;
#[path = "gpui_architecture.rs"]
mod architecture;
#[path = "gpui_mcp.rs"]
mod automation;
#[path = "gpui_coffee.rs"]
mod coffee;
#[path = "gpui_files.rs"]
mod files;
#[path = "gpui_gpu_mesh.rs"]
mod gpu_mesh;
#[path = "gpui_helpers.rs"]
mod helpers;
#[path = "gpui_home.rs"]
mod home;
#[path = "gpui_title_tools.rs"]
mod title_tools;

#[path = "gpui_hotspots.rs"]
mod hotspots;
#[path = "gpui_ifc.rs"]
mod ifc;
#[path = "gpui_layout.rs"]
mod layout;
#[path = "gpui_lighting.rs"]
mod lighting;
#[path = "gpui_material_thumbnails.rs"]
mod material_thumbnails;
#[path = "gpui_materials.rs"]
mod materials;
#[path = "gpui_parameters.rs"]
mod parameters;
#[path = "gpui_placement.rs"]
mod placement;
#[path = "gpui_postprocess.rs"]
mod postprocess;
#[path = "gpui_procedural.rs"]
mod procedural;
#[path = "gpui_scripts.rs"]
mod scripts;
#[path = "gpui_settings.rs"]
mod settings;
#[path = "gpui_texture_edit.rs"]
mod texture_edit;
#[path = "gpui_textures.rs"]
mod textures;
#[path = "gpui_thumbnails.rs"]
mod thumbnails;

use crate::MeshcraftApp;
use crate::viewport::{
    ConstructionGuide, ConstructionGuideKind, GridNormalAxis, SnapKind, SnapResult, ToolFeedback,
    ToolPreview,
};
use gpui::{
    App, Application, Context, Entity, ImageSource, Render, RenderImage, SharedString, Styled,
    Window, WindowBounds, WindowOptions, canvas, div, img, prelude::*, px, rgb, size,
};
use gpui_component::{
    Disableable, Selectable, Sizable, Theme, ThemeMode,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
};
use image::{Frame, ImageBuffer, Rgba};
use meshcraft_core::{
    commands::{CommandCompletion, CommandDescriptor, CommandPayload, CommandValueType},
    document::{Document, ModelSettings, Rgba8, VertexId},
    geometry::{Vec2 as ModelVec2, Vec3},
    selection::{EditContext, SelectedEntity, SelectionMode, SelectionTarget},
};
use raylib::{
    consts::PixelFormat,
    prelude::{
        Camera3D, Color, RaylibDraw, RaylibDraw3D, RaylibMode3DExt, RaylibRenderTexture2D,
        RaylibTexture2D, RaylibTextureModeExt, RenderTexture2D, TraceLogLevel,
        Vector3 as RayVector3,
    },
};
use serde_json::{Value, json};

const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
const PREVIEW_PROGRAM_SOURCE: &str = "meshcraft.previewProgramSource";
const MENU_NAMES: &[&str] = crate::functional_ui::SHELF_GROUPS;
const RIBBON_TABS: &[&str] = crate::functional_ui::RIBBON_TABS;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ViewportLayout {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OrbitCamera {
    target: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
    field_of_view: f32,
    orthographic: bool,
    up: Vec3,
    eye: Option<Vec3>,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        Self {
            target: Vec3::new(0.0, 0.0, 0.0),
            yaw: 45.0_f32.to_radians(),
            pitch: 28.0_f32.to_radians(),
            distance: 15.0,
            field_of_view: 45.0,
            orthographic: false,
            up: Vec3::Y,
            eye: None,
        }
    }
}

impl OrbitCamera {
    /// Move eye and target together along the view axis without changing zoom or orientation.
    fn travel_by_wheel(&mut self, steps: f32) {
        let delta = (self.target - self.position()) * (f64::from(steps) * 0.12);
        self.target += delta;
        if let Some(eye) = &mut self.eye {
            *eye += delta;
        }
    }

    fn orbit_by_drag(&mut self, dx: f32, dy: f32) {
        self.up = Vec3::Y;
        self.yaw -= dx * 0.005;
        self.pitch = (self.pitch + dy * 0.005).clamp(-85.0_f32.to_radians(), 85.0_f32.to_radians());
    }

    fn set_perspective(&mut self) {
        let offset = self.position() - self.target;
        self.yaw = offset.x.atan2(offset.z) as f32;
        self.pitch = (offset.y / offset.length().max(1e-12))
            .clamp(-1., 1.)
            .asin() as f32;
        self.pitch = self.pitch.clamp(-85_f32.to_radians(), 85_f32.to_radians());
        self.eye = None;
        self.up = Vec3::Y;
        self.orthographic = false;
    }

    fn position(self) -> Vec3 {
        if let Some(eye) = self.eye {
            return eye;
        }
        let horizontal = self.distance * self.pitch.cos();
        self.target
            + Vec3::new(
                f64::from(horizontal * self.yaw.sin()),
                self.distance as f64 * self.pitch.sin() as f64,
                f64::from(horizontal * self.yaw.cos()),
            )
    }

    fn ray(self, x: f32, y: f32, width: f32, height: f32) -> Option<(Vec3, Vec3)> {
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let position = self.position();
        let forward = (self.target - position).try_normalized(1.0e-12)?;
        let right = forward.cross(self.up).try_normalized(1.0e-12)?;
        let up = right.cross(forward).try_normalized(1.0e-12)?;
        let scale = (self.field_of_view.to_radians() * 0.5).tan() as f64;
        let aspect = f64::from(width / height);
        let ndc_x = (2.0 * f64::from(x) / f64::from(width) - 1.0) * aspect * scale;
        let ndc_y = (1.0 - 2.0 * f64::from(y) / f64::from(height)) * scale;
        if self.orthographic {
            return Some((
                position + (right * ndc_x + up * ndc_y) * f64::from(self.distance),
                forward,
            ));
        }
        let direction = (forward + right * ndc_x + up * ndc_y).try_normalized(1.0e-12)?;
        Some((position, direction))
    }

    fn fit(&mut self, document: &Document) {
        let Ok(occurrences) = document.scene_geometry_refs() else {
            return;
        };
        let mut minimum = Vec3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY);
        let mut maximum = Vec3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut found = false;
        for occurrence in occurrences {
            let Some(resolved) = document.resolve_occurrence(&occurrence) else {
                continue;
            };
            let Some(geometry) = document.effective_geometry(&occurrence) else {
                continue;
            };
            for point in geometry
                .vertices
                .values()
                .map(|v| resolved.world_transform.transform_point(v.position))
                .chain(
                    document
                        .procedural_object_world_bounds(&occurrence)
                        .into_iter()
                        .flat_map(meshcraft_core::document::procedural::bounds_corners),
                )
            {
                minimum.x = minimum.x.min(point.x);
                minimum.y = minimum.y.min(point.y);
                minimum.z = minimum.z.min(point.z);
                maximum.x = maximum.x.max(point.x);
                maximum.y = maximum.y.max(point.y);
                maximum.z = maximum.z.max(point.z);
                found = true;
            }
        }
        if found {
            self.target = (minimum + maximum) * 0.5;
            self.distance = (maximum - minimum).length().max(3.0) as f32 * 1.6;
        }
    }
}

#[derive(Clone)]
struct RenderScene {
    document: Arc<Document>,
    annotations: Arc<Vec<meshcraft_core::document::annotations::Annotation>>,
    grid_visible: bool,
    grid_normal_axis: String,
    grid_extent: i32,
    selection: Vec<SelectionTarget>,
    display_policy: meshcraft_core::selection::SelectionDisplayPolicy,
    edit_context: EditContext,
    guides: Vec<ConstructionGuide>,
    guides_visible: bool,
    cursor: Option<SnapResult>,
    cursor_axes: Option<[Vec3; 3]>,
    preview: Option<ToolPreview>,
    reference_edges: Vec<[Vec3; 2]>,
    selection_rect: Option<([f32; 4], bool)>,
    hotspot_drag: Option<(meshcraft_core::document::OccurrenceRef, String, Vec3)>,
    /// The project's folder; relative texture paths resolve against it.
    texture_root: Option<std::path::PathBuf>,
    /// A material placement being dragged, shown before it is committed.
    texture_preview: Option<(String, meshcraft_core::document::texture_mapping::Placement)>,
    /// The tile outline the texture edit mode shows, in world space.
    texture_tile: Option<texture_edit::Frame>,
    architecture_handles: Arc<Vec<architecture::Handle>>,
    control_scale: f32,
    grid_spacing: f64,
    normal_line_width: f32,
    black_model_lines: bool,
    thick_line_width: f32,
    antialiasing: postprocess::Antialiasing,
    lighting: lighting::Lighting,
    /// A still picture, such as a material thumbnail: this background colour and
    /// no camera target marker.
    backdrop: Option<Rgba8>,
}

impl RenderScene {
    fn same_frame(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.document, &other.document)
            && Arc::ptr_eq(&self.annotations, &other.annotations)
            && self.selection == other.selection
            && self.display_policy == other.display_policy
            && self.edit_context == other.edit_context
            && self.grid_visible == other.grid_visible
            && self.grid_normal_axis == other.grid_normal_axis
            && self.grid_extent == other.grid_extent
            && self.guides == other.guides
            && self.guides_visible == other.guides_visible
            && self.cursor == other.cursor
            && self.cursor_axes == other.cursor_axes
            && match (&self.preview, &other.preview) {
                (
                    Some(ToolPreview::Placement {
                        edges: a,
                        transform: x,
                    }),
                    Some(ToolPreview::Placement {
                        edges: b,
                        transform: y,
                    }),
                ) => Arc::ptr_eq(a, b) && x == y,
                _ => self.preview == other.preview,
            }
            && self.reference_edges == other.reference_edges
            && self.selection_rect == other.selection_rect
            && self.hotspot_drag == other.hotspot_drag
            && self.texture_root == other.texture_root
            && self.texture_preview == other.texture_preview
            && self.texture_tile == other.texture_tile
            && Arc::ptr_eq(&self.architecture_handles, &other.architecture_handles)
            && self.control_scale == other.control_scale
            && self.grid_spacing == other.grid_spacing
            && self.black_model_lines == other.black_model_lines
            && self.normal_line_width == other.normal_line_width
            && self.thick_line_width == other.thick_line_width
            && self.antialiasing == other.antialiasing
            && self.lighting == other.lighting
            && self.backdrop == other.backdrop
    }
}

impl Default for RenderScene {
    fn default() -> Self {
        Self {
            document: Arc::new(Document::new()),
            annotations: Arc::default(),
            grid_visible: true,
            grid_normal_axis: "y".to_owned(),
            grid_extent: 32,
            selection: Vec::new(),
            display_policy: meshcraft_core::selection::SelectionDisplayPolicy::default(),
            edit_context: EditContext::Document,
            guides: Vec::new(),
            guides_visible: true,
            cursor: None,
            cursor_axes: None,
            preview: None,
            reference_edges: vec![],
            selection_rect: None,
            hotspot_drag: None,
            texture_root: None,
            texture_preview: None,
            texture_tile: None,
            architecture_handles: Arc::default(),
            control_scale: 1.,
            grid_spacing: 1.0,
            normal_line_width: 1.0,
            black_model_lines: true,
            thick_line_width: 3.0,
            antialiasing: postprocess::Antialiasing::default(),
            lighting: lighting::Lighting::default(),
            backdrop: None,
        }
    }
}

#[derive(Clone)]
struct ViewFrame {
    image: Arc<RenderImage>,
    sequence: u64,
    frame_ms: f32,
    request_revision: u64,
    procedural_diagnostics: Vec<String>,
    procedural_candidates: usize,
    procedural_draw_calls: usize,
}

#[derive(Clone)]
struct ViewportBridge {
    layout: Arc<Mutex<ViewportLayout>>,
    camera: Arc<Mutex<OrbitCamera>>,
    scene: Arc<RwLock<Arc<RenderScene>>>,
    frame: Arc<Mutex<Option<ViewFrame>>>,
    redraw: Arc<(Mutex<u64>, Condvar)>,
    preview: Arc<Mutex<Option<ViewportBridge>>>,
    bakes: Arc<Mutex<Vec<crate::app::BakeCaptureRequest>>>,
    material_thumbnails: Arc<Mutex<material_thumbnails::Queue>>,
    gpu_memory: Arc<Mutex<Option<crate::resource_stats::GpuMemory>>>,
}

impl ViewportBridge {
    fn new() -> Self {
        Self {
            layout: Arc::new(Mutex::new(ViewportLayout::default())),
            camera: Arc::new(Mutex::new(OrbitCamera::default())),
            scene: Arc::new(RwLock::new(Arc::new(RenderScene::default()))),
            frame: Arc::new(Mutex::new(None)),
            redraw: Arc::new((Mutex::new(1), Condvar::new())),
            preview: Arc::new(Mutex::new(None)),
            bakes: Arc::new(Mutex::new(Vec::new())),
            material_thumbnails: Arc::default(),
            gpu_memory: Arc::new(Mutex::new(None)),
        }
    }

    fn publish_layout(&self, layout: ViewportLayout) {
        if let Ok(mut current) = self.layout.lock() {
            if *current == layout {
                return;
            }
            *current = layout;
        }
        self.request_redraw();
    }

    fn publish_camera(&self, camera: OrbitCamera) {
        if let Ok(mut current) = self.camera.lock() {
            if *current == camera {
                return;
            }
            *current = camera;
        }
        self.request_redraw();
    }

    fn publish_scene(&self, scene: RenderScene) {
        if let Ok(mut current) = self.scene.write() {
            if current.same_frame(&scene) {
                return;
            }
            *current = Arc::new(scene);
        }
        self.request_redraw();
    }

    fn request_redraw(&self) {
        let (revision, changed) = &*self.redraw;
        if let Ok(mut revision) = revision.lock() {
            *revision = revision.wrapping_add(1);
            changed.notify_one();
        }
    }

    fn latest_frame(&self) -> Option<ViewFrame> {
        self.frame.lock().ok().and_then(|frame| frame.clone())
    }
}

#[derive(Clone)]
struct ShutdownSignal {
    stop: Arc<AtomicBool>,
    finished: Arc<(Mutex<bool>, Condvar)>,
    redraw: Arc<(Mutex<u64>, Condvar)>,
}

impl ShutdownSignal {
    fn stop_and_wait(&self) {
        self.stop.store(true, Ordering::Release);
        self.redraw.1.notify_all();
        let (finished, changed) = &*self.finished;
        let Ok(finished) = finished.lock() else {
            return;
        };
        let _finished = changed.wait_while(finished, |finished| !*finished);
    }
}

struct RenderThreadGuard(Arc<(Mutex<bool>, Condvar)>);

impl Drop for RenderThreadGuard {
    fn drop(&mut self) {
        let (finished, changed) = &*self.0;
        if let Ok(mut finished) = finished.lock() {
            *finished = true;
            changed.notify_all();
        }
    }
}

struct RaylibWorker {
    bridge: ViewportBridge,
    shutdown: ShutdownSignal,
    thread: Option<JoinHandle<()>>,
}

impl RaylibWorker {
    fn start() -> Self {
        let bridge = ViewportBridge::new();
        let worker_bridge = bridge.clone();
        let shutdown = ShutdownSignal {
            stop: Arc::new(AtomicBool::new(false)),
            finished: Arc::new((Mutex::new(false), Condvar::new())),
            redraw: bridge.redraw.clone(),
        };
        let worker_stop = shutdown.stop.clone();
        let worker_finished = shutdown.finished.clone();
        let thread = thread::Builder::new()
            .name("meshcraft-raylib-offscreen".into())
            .spawn(move || render_loop(worker_bridge, worker_stop, worker_finished))
            .expect("start raylib offscreen renderer");
        Self {
            bridge,
            shutdown,
            thread: Some(thread),
        }
    }

    fn stop(&mut self) {
        self.shutdown.stop_and_wait();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for RaylibWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn render_loop(
    bridge: ViewportBridge,
    stop: Arc<AtomicBool>,
    finished: Arc<(Mutex<bool>, Condvar)>,
) {
    let _finished = RenderThreadGuard(finished);
    let (mut rl, thread) = raylib::init()
        .log_level(TraceLogLevel::LOG_WARNING)
        .size(640, 480)
        .title("Meshcraft offscreen renderer")
        .hidden()
        .build();
    rl.set_target_fps(60);
    let mut size = (640_u32, 480_u32);
    let mut target = match rl.load_render_texture(&thread, size.0, size.1) {
        Ok(target) => target,
        Err(error) => {
            eprintln!("create raylib viewport render target: {error}");
            return;
        }
    };
    let mut resolved = rl
        .load_render_texture(&thread, size.0, size.1)
        .expect("antialias target");
    let mut resolve = postprocess::Resolve::new(&mut rl, &thread);
    target.texture_mut().set_texture_filter(
        &thread,
        raylib::consts::TextureFilter::TEXTURE_FILTER_BILINEAR,
    );
    let mut lighting = lighting::Renderer::new(&mut rl, &thread);
    let mut thumbnail_renderer = None;
    let mut sequence = 0_u64;
    let mut rendered_revision = 0;
    let gpu_probe = resource_stats::GlMemoryProbe::new();
    let mut gpu_sample_at: Option<Instant> = None;

    while !stop.load(Ordering::Acquire) && !rl.window_should_close() {
        if let Some(probe) = &gpu_probe
            && gpu_sample_at
                .is_none_or(|last| last.elapsed() >= crate::resource_stats::SAMPLE_INTERVAL)
        {
            if let Ok(mut usage) = bridge.gpu_memory.lock() {
                *usage = probe.sample();
            }
            gpu_sample_at = Some(Instant::now());
        }
        let (revision, changed) = &*bridge.redraw;
        let Ok(revision) = revision.lock() else {
            break;
        };
        let idle = |revision: &mut u64| {
            *revision == rendered_revision
                && !lighting.gpu.procedural.animated
                && !lighting.gpu.textures.pending()
                && !stop.load(Ordering::Acquire)
        };
        let next_revision = if gpu_probe.is_some() {
            match changed.wait_timeout_while(revision, crate::resource_stats::SAMPLE_INTERVAL, idle)
            {
                Ok((revision, _)) if !stop.load(Ordering::Acquire) => {
                    if *revision == rendered_revision
                        && !lighting.gpu.procedural.animated
                        && !lighting.gpu.textures.pending()
                    {
                        continue;
                    }
                    *revision
                }
                _ => break,
            }
        } else {
            match changed.wait_while(revision, idle) {
                Ok(revision) if !stop.load(Ordering::Acquire) => *revision,
                _ => break,
            }
        };
        rendered_revision = next_revision;

        let bakes = bridge
            .bakes
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        for request in bakes {
            let result = procedural::object_bake::capture(
                &request.document,
                &request.paths,
                lighting.gpu.procedural.capture_time(),
            );
            let _ = request.reply.send(result);
        }
        if material_thumbnails::render_pending(
            &mut rl,
            &thread,
            &bridge.material_thumbnails,
            &mut thumbnail_renderer,
        ) {
            bridge.request_redraw();
        }
        let active_bridge = bridge
            .preview
            .lock()
            .ok()
            .and_then(|p| p.clone())
            .unwrap_or_else(|| bridge.clone());
        let bridge = &active_bridge;
        let frame_start = Instant::now();
        let layout = bridge.layout.lock().map(|value| *value).unwrap_or_default();
        let wanted = (layout.width.max(1), layout.height.max(1));
        if wanted != size {
            match rl.load_render_texture(&thread, wanted.0, wanted.1) {
                Ok(new_target) => {
                    target = new_target;
                    target.texture_mut().set_texture_filter(
                        &thread,
                        raylib::consts::TextureFilter::TEXTURE_FILTER_BILINEAR,
                    );
                    resolved = rl
                        .load_render_texture(&thread, wanted.0, wanted.1)
                        .expect("resize antialias target");
                    size = wanted;
                }
                Err(error) => eprintln!("resize raylib viewport render target: {error}"),
            }
        }
        let camera = bridge.camera.lock().map(|value| *value).unwrap_or_default();
        let scene = bridge
            .scene
            .read()
            .map(|value| Arc::clone(&value))
            .unwrap_or_else(|_| Arc::new(RenderScene::default()));
        lighting.prepare(&mut rl, &thread, &scene);
        draw_offscreen_scene(
            &mut rl,
            &thread,
            &mut target,
            camera,
            &scene,
            sequence,
            &mut lighting,
        );
        let output = if scene.antialiasing == postprocess::Antialiasing::Off {
            &target
        } else {
            resolve.draw(&mut rl, &thread, &target, &mut resolved, scene.antialiasing);
            &resolved
        };
        let Some(image) = copy_target_to_gpui_image(output) else {
            eprintln!("could not copy raylib viewport target into a GPUI image");
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        sequence = sequence.saturating_add(1);
        if let Ok(mut current) = bridge.frame.lock() {
            *current = Some(ViewFrame {
                image: Arc::new(RenderImage::new(vec![Frame::new(image)])),
                sequence,
                frame_ms: frame_start.elapsed().as_secs_f32() * 1_000.0,
                request_revision: next_revision,
                procedural_diagnostics: lighting
                    .gpu
                    .procedural
                    .diagnostics
                    .iter()
                    .cloned()
                    .chain(lighting.gpu.textures.errors())
                    .collect(),
                procedural_candidates: lighting.gpu.procedural.candidates,
                procedural_draw_calls: lighting.gpu.procedural.draw_calls,
            });
        }
        let elapsed = frame_start.elapsed();
        if elapsed < FRAME_INTERVAL {
            thread::sleep(FRAME_INTERVAL - elapsed);
        }
    }
}

fn draw_offscreen_scene(
    rl: &mut raylib::RaylibHandle,
    thread: &raylib::RaylibThread,
    target: &mut RenderTexture2D,
    orbit: OrbitCamera,
    scene_data: &RenderScene,
    _sequence: u64,
    lighting: &mut lighting::Renderer,
) {
    let position = orbit.position();
    let target_height = target.height() as f32;
    let target_width = target.width() as f32;
    let camera = if orbit.orthographic {
        Camera3D::orthographic(
            ray_vec3(position),
            ray_vec3(orbit.target),
            ray_vec3(orbit.up),
            orbit.distance * 2. * (orbit.field_of_view.to_radians() * 0.5).tan(),
        )
    } else {
        Camera3D::perspective(
            ray_vec3(position),
            ray_vec3(orbit.target),
            ray_vec3(orbit.up),
            orbit.field_of_view,
        )
    };
    let mut drawing = rl.begin_texture_mode(thread, target);
    drawing.clear_background(
        scene_data
            .backdrop
            .map_or(Color::new(224, 236, 247, 255), ray_color),
    );
    {
        let mut view = drawing.begin_mode3D(camera);
        lighting.draw(&mut view, scene_data, orbit, (target_width, target_height));
        annotations::draw(
            &mut view,
            scene_data,
            orbit,
            target_height,
            &lighting.selection,
        );
        if scene_data.grid_visible {
            draw_grid(
                &mut view,
                scene_data.grid_spacing,
                scene_data.grid_extent,
                &scene_data.grid_normal_axis,
            );
        }
        if scene_data.guides_visible {
            draw_guides(&mut view, &scene_data.guides, scene_data.grid_spacing);
        }
        if let (Some(cursor), Some(axes)) = (scene_data.cursor, scene_data.cursor_axes) {
            helpers::draw_point_field(
                &mut view,
                cursor.point,
                axes,
                scene_data.grid_spacing,
                orbit,
                target_height,
            );
            draw_cursor(&mut view, cursor, axes, orbit, target_height);
        }
        if !scene_data.reference_edges.is_empty() {
            draw_preview(
                &mut view,
                &ToolPreview::Transform {
                    edges: scene_data.reference_edges.clone(),
                },
                scene_data
                    .thick_line_width
                    .max(scene_data.normal_line_width),
                (target_width, target_height),
                &mut lighting.gpu,
                1,
            );
        }
        if let Some(ToolPreview::Placement { transform, .. }) = scene_data.preview.as_ref() {
            lighting.placement.draw(
                &mut view,
                *transform,
                scene_data
                    .thick_line_width
                    .max(scene_data.normal_line_width),
                (target_width, target_height),
            );
        } else if let Some(preview) = scene_data.preview.as_ref() {
            draw_preview(
                &mut view,
                preview,
                scene_data
                    .thick_line_width
                    .max(scene_data.normal_line_width),
                (target_width, target_height),
                &mut lighting.gpu,
                0,
            );
        }
        if scene_data.backdrop.is_none() {
            helpers::draw_camera_target(&mut view, orbit, target_height);
        }
    }
    hotspots::draw(
        &mut drawing,
        scene_data,
        orbit,
        (target_width, target_height),
        &lighting.handles,
        &lighting.selection,
    );
    architecture::draw(
        &mut drawing,
        &scene_data.architecture_handles,
        orbit,
        (target_width, target_height),
        scene_data.control_scale,
    );
    if let Some(frame) = &scene_data.texture_tile {
        texture_edit::draw(&mut drawing, frame, orbit, (target_width, target_height));
    }
    if let Some((rect, crossing)) = scene_data.selection_rect {
        let fill = if crossing {
            Color::new(27, 176, 132, 56)
        } else {
            Color::new(40, 125, 230, 48)
        };
        let outline = if crossing {
            Color::new(25, 170, 125, 255)
        } else {
            Color::new(36, 112, 225, 255)
        };
        let x = rect[0].min(rect[2]) as i32;
        let y = rect[1].min(rect[3]) as i32;
        let width = (rect[2] - rect[0]).abs() as i32;
        let height = (rect[3] - rect[1]).abs() as i32;
        drawing.draw_rectangle(x, y, width, height, fill);
        drawing.draw_rectangle_lines(x, y, width, height, outline);
    }
}

fn draw_grid(scene: &mut impl RaylibDraw3D, spacing: f64, extent: i32, normal_axis: &str) {
    let spacing = if spacing.is_finite() && spacing > 0.0 {
        spacing as f32
    } else {
        1.0
    };
    let extent = extent.clamp(1, 1000);
    let minor = Color::new(142, 160, 176, 255);
    let major = Color::new(97, 119, 139, 255);
    for step in -extent..=extent {
        let coordinate = step as f32 * spacing;
        let color = if step % 5 == 0 { major } else { minor };
        match normal_axis {
            "x" => {
                scene.draw_line3D(
                    RayVector3::new(0.0, -(extent as f32) * spacing, coordinate),
                    RayVector3::new(0.0, extent as f32 * spacing, coordinate),
                    color,
                );
                scene.draw_line3D(
                    RayVector3::new(0.0, coordinate, -(extent as f32) * spacing),
                    RayVector3::new(0.0, coordinate, extent as f32 * spacing),
                    color,
                );
            }
            "z" => {
                scene.draw_line3D(
                    RayVector3::new(-(extent as f32) * spacing, coordinate, 0.0),
                    RayVector3::new(extent as f32 * spacing, coordinate, 0.0),
                    color,
                );
                scene.draw_line3D(
                    RayVector3::new(coordinate, -(extent as f32) * spacing, 0.0),
                    RayVector3::new(coordinate, extent as f32 * spacing, 0.0),
                    color,
                );
            }
            _ => {
                scene.draw_line3D(
                    RayVector3::new(-(extent as f32) * spacing, 0.0, coordinate),
                    RayVector3::new(extent as f32 * spacing, 0.0, coordinate),
                    color,
                );
                scene.draw_line3D(
                    RayVector3::new(coordinate, 0.0, -(extent as f32) * spacing),
                    RayVector3::new(coordinate, 0.0, extent as f32 * spacing),
                    color,
                );
            }
        }
    }
    let axis_origin = match normal_axis {
        "x" => RayVector3::new(0.0, 0.0, 0.0),
        "z" => RayVector3::new(0.0, 0.0, 0.01),
        _ => RayVector3::new(0.0, 0.01, 0.0),
    };
    let (red_end, blue_end) = match normal_axis {
        "x" => (
            RayVector3::new(axis_origin.x, axis_origin.y + 40.0 * spacing, axis_origin.z),
            RayVector3::new(axis_origin.x, axis_origin.y, axis_origin.z + 40.0 * spacing),
        ),
        "z" => (
            RayVector3::new(axis_origin.x + 40.0 * spacing, axis_origin.y, axis_origin.z),
            RayVector3::new(axis_origin.x, axis_origin.y + 40.0 * spacing, axis_origin.z),
        ),
        _ => (
            RayVector3::new(axis_origin.x + 40.0 * spacing, axis_origin.y, axis_origin.z),
            RayVector3::new(axis_origin.x, axis_origin.y, axis_origin.z + 40.0 * spacing),
        ),
    };
    scene.draw_line3D(axis_origin, red_end, Color::new(198, 76, 70, 255));
    scene.draw_line3D(axis_origin, blue_end, Color::new(68, 117, 186, 255));
}

fn ray_color(color: Rgba8) -> Color {
    Color::new(color.red, color.green, color.blue, color.alpha)
}
fn ray_vec3(point: Vec3) -> RayVector3 {
    RayVector3::new(point.x as f32, point.y as f32, point.z as f32)
}

fn draw_guides(scene: &mut impl RaylibDraw3D, guides: &[ConstructionGuide], spacing: f64) {
    helpers::draw_guides(scene, guides, spacing);
}

/// World length of one screen pixel at a point, so overlays keep their size in any unit scale.
fn world_per_pixel(camera: OrbitCamera, viewport_height: f32, point: Vec3) -> f64 {
    let position = camera.position();
    let depth = if camera.orthographic {
        f64::from(camera.distance)
    } else {
        (camera.target - position)
            .try_normalized(1.0e-12)
            .map_or(f64::from(camera.distance), |forward| {
                (point - position).dot(forward).max(1.0e-6)
            })
    };
    2.0 * depth * (camera.field_of_view.to_radians() * 0.5).tan() as f64
        / f64::from(viewport_height.max(1.0))
}

const CURSOR_AXIS_PIXELS: f64 = 46.0;
const CURSOR_BULLET_PIXELS: f64 = 4.0;

fn draw_cursor(
    scene: &mut impl RaylibDraw3D,
    cursor: SnapResult,
    axes: [Vec3; 3],
    camera: OrbitCamera,
    viewport_height: f32,
) {
    let origin = ray_vec3(cursor.point);
    let pixel = world_per_pixel(camera, viewport_height, cursor.point);
    let colors = [
        Color::new(217, 69, 62, 255),
        Color::new(51, 155, 94, 255),
        Color::new(58, 112, 204, 255),
    ];
    for (axis, color) in axes.into_iter().zip(colors) {
        let tip = cursor.point + axis * (CURSOR_AXIS_PIXELS * pixel);
        scene.draw_line3D(origin, ray_vec3(tip), color);
    }
    scene.draw_sphere(
        origin,
        (CURSOR_BULLET_PIXELS * pixel) as f32,
        Color::new(55, 66, 78, 255),
    );
}

fn draw_preview(
    scene: &mut impl RaylibDraw3D,
    preview: &ToolPreview,
    width: f32,
    size: (f32, f32),
    gpu: &mut gpu_mesh::Scene,
    slot: usize,
) {
    let mut edges = Vec::<[Vec3; 2]>::new();
    let mut triangles = Vec::<([Vec3; 3], Rgba8)>::new();
    match preview {
        ToolPreview::Point { position } => {
            scene.draw_sphere(ray_vec3(*position), 0.075, Color::new(235, 128, 38, 255));
        }
        ToolPreview::Cuboid(cuboid) => {
            let p = cuboid.origin;
            let d = cuboid.dimensions;
            let points = [
                p,
                p + Vec3::new(d.x, 0.0, 0.0),
                p + Vec3::new(d.x, d.y, 0.0),
                p + Vec3::new(0.0, d.y, 0.0),
                p + Vec3::new(0.0, 0.0, d.z),
                p + Vec3::new(d.x, 0.0, d.z),
                p + d,
                p + Vec3::new(0.0, d.y, d.z),
            ];
            for [a, b] in [
                [0, 1],
                [1, 2],
                [2, 3],
                [3, 0],
                [4, 5],
                [5, 6],
                [6, 7],
                [7, 4],
                [0, 4],
                [1, 5],
                [2, 6],
                [3, 7],
            ] {
                edges.push([points[a], points[b]]);
            }
        }
        ToolPreview::Line { start, end } => edges.push([*start, *end]),
        ToolPreview::PlanarShape {
            outline, closed, ..
        }
        | ToolPreview::Polyline { outline, closed } => add_path_edges(&mut edges, outline, *closed),
        ToolPreview::Placement {
            edges: source,
            transform,
        } => {
            edges.extend(
                source
                    .iter()
                    .map(|edge| edge.map(|point| transform.transform_point(point))),
            );
        }
        ToolPreview::Transform { edges: source }
        | ToolPreview::LineOffset { edges: source, .. } => {
            for edge in source {
                if edge[0] == edge[1] {
                    scene.draw_sphere(ray_vec3(edge[0]), 0.075, Color::new(235, 128, 38, 255));
                } else {
                    edges.push(*edge);
                }
            }
        }
        ToolPreview::Array {
            edges: source,
            copies,
            displacement,
        } => {
            for copy in 1..=*copies {
                edges.extend(source.iter().map(|[a, b]| {
                    [
                        *a + *displacement * copy as f64,
                        *b + *displacement * copy as f64,
                    ]
                }));
            }
        }
        ToolPreview::ArrayOffsets {
            edges: source,
            offsets,
            ..
        } => {
            for offset in offsets {
                edges.extend(source.iter().map(|[a, b]| [*a + *offset, *b + *offset]));
            }
        }
        ToolPreview::ArrayTransforms {
            edges: source,
            transforms,
            ..
        } => {
            for transform in transforms {
                edges.extend(
                    source.iter().map(|[a, b]| {
                        [transform.transform_point(*a), transform.transform_point(*b)]
                    }),
                );
            }
        }
        ToolPreview::PushPull {
            edges: source,
            triangles: faces,
        }
        | ToolPreview::Primitive {
            edges: source,
            triangles: faces,
        } => {
            edges.extend(source.iter().copied());
            triangles.extend(faces.iter().copied());
        }
        ToolPreview::Paint {
            edges: source,
            triangles: faces,
            color,
        } => {
            edges.extend(source.iter().copied());
            triangles.extend(faces.iter().copied().map(|triangle| (triangle, *color)));
        }
    }
    unsafe {
        raylib::ffi::rlDisableBackfaceCulling();
    }
    for ([a, b, c], face_color) in triangles {
        scene.draw_triangle3D(ray_vec3(a), ray_vec3(b), ray_vec3(c), ray_color(face_color));
    }
    gpu.draw_feedback(&edges, width, size, slot);
    unsafe {
        raylib::ffi::rlDrawRenderBatchActive();
        raylib::ffi::rlEnableBackfaceCulling();
    }
}

fn add_path_edges(edges: &mut Vec<[Vec3; 2]>, points: &[Vec3], closed: bool) {
    edges.extend(points.windows(2).map(|pair| [pair[0], pair[1]]));
    if closed && points.len() > 2 {
        edges.push([points[points.len() - 1], points[0]]);
    }
}

fn copy_target_to_gpui_image(
    target: &impl RaylibRenderTexture2D,
) -> Option<ImageBuffer<Rgba<u8>, Vec<u8>>> {
    let image = target.texture().load_image().ok()?;
    let width = u32::try_from(image.width()).ok()?;
    let height = u32::try_from(image.height()).ok()?;
    if image.format() != PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 {
        return None;
    }
    let bytes = usize::try_from(width.checked_mul(height)?.checked_mul(4)?).ok()?;
    // Raylib's texture readback owns a tightly packed RGBA buffer until the image is dropped.
    let rgba = unsafe { slice::from_raw_parts(image.data().cast::<u8>(), bytes) };
    let mut bgra = rgba.to_vec();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let mut output = ImageBuffer::from_raw(width, height, bgra)?;
    image::imageops::flip_vertical_in_place(&mut output);
    Some(output)
}

#[derive(Clone, Copy)]
struct PointerPick {
    origin: Vec3,
    direction: Vec3,
    radius: f64,
    point: Vec3,
    snap: SnapResult,
}

#[derive(Clone, Copy)]
struct SelectionGesture {
    start: (f32, f32),
    modifiers: egui::Modifiers,
}

struct RaylibCanvas {
    bridge: ViewportBridge,
    frame_watch_started: bool,
    presented_image: Option<Arc<RenderImage>>,
}

fn replace_presented_image(
    current: &mut Option<Arc<RenderImage>>,
    next: &Arc<RenderImage>,
) -> Option<Arc<RenderImage>> {
    if current.as_ref().is_some_and(|image| image.id == next.id) {
        return None;
    }
    current.replace(Arc::clone(next))
}

impl Render for RaylibCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.frame_watch_started {
            self.frame_watch_started = true;
            cx.on_release_in(window, |canvas, window, _| {
                if let Some(image) = canvas.presented_image.take() {
                    retire_viewport_image(window, image);
                }
            })
            .detach();
            let bridge = self.bridge.clone();
            let initial_sequence = bridge.latest_frame().map_or(0, |frame| frame.sequence);
            cx.spawn_in(window, async move |canvas, cx| {
                let mut last_sequence = initial_sequence;
                loop {
                    gpui::Timer::after(Duration::from_millis(16)).await;
                    if canvas.upgrade().is_none() {
                        break;
                    }
                    let sequence = bridge.latest_frame().map_or(0, |frame| frame.sequence);
                    if sequence > last_sequence {
                        last_sequence = sequence;
                        if canvas.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }
            })
            .detach();
        }
        match self.bridge.latest_frame() {
            Some(frame) => {
                if let Some(retired) =
                    replace_presented_image(&mut self.presented_image, &frame.image)
                {
                    // RenderImage's Arc only owns CPU pixels. Atlas entries require explicit eviction.
                    retire_viewport_image(window, retired);
                }
                img(ImageSource::Render(frame.image))
                    .size_full()
                    .into_any_element()
            }
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(0x334155))
                .child("Starting raylib viewport…")
                .into_any_element(),
        }
    }
}

fn retire_viewport_image(window: &Window, image: Arc<RenderImage>) {
    // A canvas can disappear after GPUI has queued its atlas upload in this
    // frame. A callback runs before presentation, so allow one complete frame
    // between retiring and evicting; immediate eviction leaves
    // Blade's pending texture initializations pointing at a removed slot.
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |window, _| {
            let _ = window.drop_image(image);
        });
    });
}

struct MeshcraftShell {
    workspace_controls: workspace_controls::Ui,
    annotations: annotations::Ui,
    architecture: architecture::Ui,
    mcp: automation::Ui,
    cached_annotations: Arc<Vec<meshcraft_core::document::annotations::Annotation>>,
    scripts: scripts::ScriptsUi,
    materials: materials::MaterialsUi,
    focus: gpui::FocusHandle,
    settings: settings::Editors,
    parameters: parameters::Ui,
    ifc: ifc::Ui,
    thumbnails: thumbnails::Ui,
    material_thumbnails: material_thumbnails::Cache,
    settings_scroll: gpui::ScrollHandle,
    open_settings_panel: Option<&'static str>,
    collapsed_settings_panels: std::collections::BTreeSet<&'static str>,
    bridge: ViewportBridge,
    viewport_canvas: Entity<RaylibCanvas>,
    resource_hud: Entity<resource_stats::Hud>,
    session: MeshcraftApp,
    camera: OrbitCamera,
    layout: ViewportLayout,
    active_ribbon_tab: &'static str,
    open_menu: Option<&'static str>,
    files: files::Ui,
    home: home::Ui,
    camera_generation: u64,
    menu_bounds: Arc<Mutex<BTreeMap<&'static str, gpui::Bounds<gpui::Pixels>>>>,
    lighting: lighting::Lighting,
    cached_document_revision: Option<u64>,
    cached_document_generation: Option<u64>,
    cached_edit_context: Option<EditContext>,
    cached_document: Arc<Document>,
    cached_scene_counts: layout::SceneCounts,
    cached_selected_mesh: Option<(
        Arc<Document>,
        u64,
        meshcraft_core::selection::SelectionMeshCounts,
    )>,
    cursor_local: Option<(f32, f32)>,
    cursor_snap: Option<SnapResult>,
    last_pick: Option<PointerPick>,
    camera_drag: Option<(gpui::MouseButton, f32, f32)>,
    walking: bool,
    walk_keys: [bool; 7],
    walk_tick: Instant,
    hotspot_drag: Option<hotspots::Drag>,
    texture_edit: texture_edit::State,
    selection_gesture: Option<SelectionGesture>,
    selection_cursor: Option<(f32, f32)>,
    command_palette_open: bool,
    palette_input: Option<Entity<InputState>>,
    palette_subscription: Option<gpui::Subscription>,
    palette_query: String,
    palette_focus_pending: bool,
    palette_clear_pending: bool,
    palette_selected: usize,
    palette_scroll: gpui::ScrollHandle,
    window_title: String,
    feedback: Option<ToolFeedback>,
    close_requested: bool,
    host_watch_started: bool,
}

impl MeshcraftShell {
    fn new(bridge: ViewportBridge, session: MeshcraftApp, cx: &mut Context<Self>) -> Self {
        let viewport_canvas = cx.new(|_| RaylibCanvas {
            bridge: bridge.clone(),
            frame_watch_started: false,
            presented_image: None,
        });
        let resource_hud = cx.new(|_| resource_stats::Hud::new(bridge.clone()));
        let mut this = Self {
            workspace_controls: workspace_controls::Ui::new(
                session.native_ui_preferences().left_panel_width,
            ),
            annotations: Default::default(),
            architecture: Default::default(),
            mcp: Default::default(),
            cached_annotations: Arc::default(),
            materials: materials::MaterialsUi::default(),
            scripts: scripts::ScriptsUi::default(),
            focus: cx.focus_handle(),
            settings: settings::Editors::default(),
            parameters: parameters::Ui::default(),
            ifc: ifc::Ui::default(),
            thumbnails: thumbnails::Ui::default(),
            material_thumbnails: material_thumbnails::Cache::default(),
            settings_scroll: gpui::ScrollHandle::new(),
            open_settings_panel: Some("UI Settings"),
            collapsed_settings_panels: Default::default(),
            camera: OrbitCamera::default(),
            layout: ViewportLayout::default(),
            active_ribbon_tab: "Home",
            open_menu: None,
            files: files::Ui::default(),
            home: home::Ui::default(),
            camera_generation: session.document_generation(),
            menu_bounds: Arc::default(),
            lighting: lighting::Lighting::default(),
            cached_document_revision: None,
            cached_document_generation: None,
            cached_edit_context: None,
            cached_document: Arc::new(session.document_snapshot()),
            cached_scene_counts: layout::SceneCounts::default(),
            cached_selected_mesh: None,
            cursor_local: None,
            cursor_snap: None,
            last_pick: None,
            camera_drag: None,
            walking: false,
            walk_keys: [false; 7],
            walk_tick: Instant::now(),
            hotspot_drag: None,
            texture_edit: texture_edit::State::default(),
            selection_gesture: None,
            selection_cursor: None,
            command_palette_open: false,
            palette_input: None,
            palette_subscription: None,
            palette_query: String::new(),
            palette_focus_pending: false,
            palette_clear_pending: false,
            palette_selected: 0,
            palette_scroll: gpui::ScrollHandle::new(),
            window_title: String::new(),
            feedback: None,
            close_requested: false,
            host_watch_started: false,
            bridge,
            viewport_canvas,
            resource_hud,
            session,
        };
        this.camera.fit(&this.session.document_snapshot());
        this.bridge.publish_camera(this.camera);
        this.refresh_scene();
        this
    }

    fn dispatch_with_clipboard(&mut self, id: &str, cx: &mut Context<Self>) {
        if matches!(id, "edit.paste" | "edit.paste_in_place") {
            self.sync_clipboard(cx);
        }
        self.dispatch(id);
    }

    fn sync_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.session.native_take_clipboard_write() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        self.session.native_set_clipboard(text);
    }

    fn toggle_command_palette(&mut self) {
        if title_tools::blocked(self) {
            return;
        }
        self.command_palette_open = !self.command_palette_open;
        self.open_menu = None;
        self.palette_focus_pending = self.command_palette_open;
        self.palette_clear_pending = self.command_palette_open;
    }

    /// Opens the list for the search box's current text and focuses the box.
    fn show_command_list(&mut self) {
        if title_tools::blocked(self) {
            return;
        }
        self.command_palette_open = true;
        self.open_menu = None;
        self.palette_focus_pending = true;
        self.palette_selected = 0;
        self.palette_scroll.scroll_to_top_of_item(0);
    }

    fn prepare_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search commands…"));
            self.palette_subscription = Some(cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => {
                            this.palette_query = input.read(cx).value().to_string();
                            this.palette_selected = 0;
                            this.palette_scroll.scroll_to_top_of_item(0);
                            if !this.palette_query.is_empty() {
                                this.command_palette_open = true;
                                this.open_menu = None;
                            }
                        }
                        // An open list keeps typed letters away from tool hotkeys.
                        InputEvent::Focus => {
                            this.command_palette_open = true;
                            this.open_menu = None;
                        }
                        InputEvent::PressEnter { .. } if this.command_palette_open => {
                            this.execute_palette_selection(window, cx);
                        }
                        _ => {}
                    }
                    cx.notify();
                },
            ));
            self.palette_input = Some(input);
        }
        if self.palette_clear_pending {
            self.palette_clear_pending = false;
            self.palette_query.clear();
            self.palette_selected = 0;
            self.palette_scroll.scroll_to_top_of_item(0);
            if let Some(input) = self.palette_input.clone() {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        if self.palette_focus_pending {
            self.palette_focus_pending = false;
            if let Some(input) = self.palette_input.clone() {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
        }
    }

    fn palette_commands(&self) -> Vec<CommandDescriptor> {
        palette_commands(MeshcraftApp::command_catalog(), &self.palette_query)
    }

    fn execute_palette_command(
        &mut self,
        command: &CommandDescriptor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command_enabled(&self.session, command) {
            self.command_palette_open = false;
            self.palette_clear_pending = true;
            window.focus(&self.focus);
            self.dispatch_with_clipboard(command.id.as_str(), cx);
        } else {
            let reason = self
                .session
                .native_command_state(command.id.as_str())
                .disabled_reason
                .unwrap_or_else(|| "This command needs arguments or a matching selection.".into());
            self.session.set_native_status(reason);
        }
    }

    fn execute_palette_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.palette_commands().get(self.palette_selected).cloned() {
            self.execute_palette_command(&command, window, cx);
        }
    }

    fn palette_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.command_palette_open {
            return false;
        }
        match key {
            "up" | "down" => {
                self.palette_selected =
                    palette_next(self.palette_selected, self.palette_commands().len(), key);
                self.palette_scroll.scroll_to_item(self.palette_selected);
            }
            "enter" => self.execute_palette_selection(window, cx),
            "escape" => {
                self.command_palette_open = false;
                self.palette_clear_pending = true;
                window.focus(&self.focus);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn refresh_scene(&mut self) {
        let revision = self.session.native_visual_revision();
        let edit_context = self.session.native_edit_context();
        if self.cached_document_revision != Some(revision)
            || self.cached_document_generation != Some(self.session.document_generation())
            || self.cached_edit_context.as_ref() != Some(&edit_context)
        {
            self.cached_edit_context = Some(edit_context);
            self.cached_document_generation = Some(self.session.document_generation());
            self.cached_document = self.session.native_view_snapshot();
            self.cached_scene_counts = layout::SceneCounts::from_document(&self.cached_document);
            self.cached_annotations = Arc::new(self.cached_document.annotations());
            self.cached_document_revision = Some(revision);
        }
        let (mut preview, feedback, cursor_axes) = match (self.cursor_snap, self.cursor_local) {
            (Some(snap), Some((x, y))) => {
                self.session.set_native_cursor_snap(Some(snap));
                let axes = self.session.native_cursor_axes(snap);
                let (preview, feedback) = self
                    .session
                    .native_tool_feedback_for_snap(snap, egui::Pos2::new(x, y));
                (preview, feedback, axes)
            }
            _ => {
                self.session.set_native_cursor_snap(None);
                (self.session.native_paste_preview(), None, None)
            }
        };
        self.feedback = feedback;
        if let Some(feedback) = self.texture_drag_feedback() {
            self.feedback = Some(feedback);
        }
        if let Some(ghost) = self.hotspot_drag_preview() {
            preview = Some(ghost);
        }
        if let Some(ghost) = self.preview_architecture_drag() {
            preview = Some(ghost);
        }
        let preferences = self.session.native_ui_preferences();
        let selection_rect =
            self.selection_gesture
                .zip(self.selection_cursor)
                .map(|(gesture, cursor)| {
                    (
                        [gesture.start.0, gesture.start.1, cursor.0, cursor.1],
                        cursor.0 < gesture.start.0,
                    )
                });
        let architecture_handles = architecture::handles(self);
        let selection_revision = self.session.native_selection_revision();
        if self
            .cached_selected_mesh
            .as_ref()
            .is_none_or(|(doc, revision, _)| {
                !Arc::ptr_eq(doc, &self.cached_document) || *revision != selection_revision
            })
        {
            self.cached_selected_mesh = Some((
                self.cached_document.clone(),
                selection_revision,
                self.session
                    .native_selection_mesh_counts(&self.cached_document),
            ));
            let status = self.session.status_text();
            let label = if status.starts_with("Window selection:") {
                Some("Window selection")
            } else if status.starts_with("Crossing selection:") {
                Some("Crossing selection")
            } else if status.starts_with("Selected:")
                || status
                    .strip_prefix("Selected ")
                    .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
            {
                Some("Selected")
            } else {
                None
            };
            if let Some(label) = label {
                let total = self.session.native_selection_summary().total();
                let mesh = &self.cached_selected_mesh.as_ref().unwrap().2;
                self.session.set_native_status(format!(
                    "{label}: {total} {} · {} edges · {} faces.",
                    if total == 1 { "entity" } else { "entities" },
                    mesh.edges,
                    mesh.faces,
                ));
            }
        }
        self.bridge.publish_scene(RenderScene {
            architecture_handles,
            control_scale: self.layout.scale,
            annotations: Arc::clone(&self.cached_annotations),
            document: Arc::clone(&self.cached_document),
            grid_visible: preferences.show_permanent_grid,
            grid_normal_axis: match preferences.grid_normal_axis {
                GridNormalAxis::X => "x",
                GridNormalAxis::Y => "y",
                GridNormalAxis::Z => "z",
            }
            .to_owned(),
            grid_extent: preferences.grid_extent as i32,
            selection: if self.architecture.drag.is_some() {
                vec![]
            } else {
                self.session.native_selection_targets()
            },
            display_policy: self.session.native_selection_display_policy(),
            edit_context: self.session.native_edit_context(),
            guides: self.session.native_construction_guides().to_vec(),
            guides_visible: self.session.native_guides_visible(),
            cursor: self.cursor_snap,
            cursor_axes,
            reference_edges: self
                .cursor_snap
                .map(|s| self.session.native_rotational_reference_edges(s.point))
                .unwrap_or_default(),
            preview,
            selection_rect,
            hotspot_drag: self
                .hotspot_drag
                .as_ref()
                .filter(|d| d.moved)
                .map(hotspots::Drag::marker),
            texture_root: self.texture_root(),
            texture_preview: self.texture_edit.preview(),
            texture_tile: self.texture_edit.frame(&self.cached_document),
            grid_spacing: self.cached_document.model_settings().grid_size,
            normal_line_width: preferences.normal_grid_width,
            black_model_lines: preferences.black_model_lines,
            thick_line_width: preferences.thick_grid_width,
            lighting: self.lighting,
            antialiasing: postprocess::Antialiasing::from_level(preferences.antialiasing_quality),
            backdrop: None,
        });
    }

    fn update_pointer(&mut self, x: f32, y: f32) {
        self.cursor_local = Some((x, y));
        let Some((origin, direction)) =
            self.camera
                .ray(x, y, self.layout.width as f32, self.layout.height as f32)
        else {
            self.cursor_snap = None;
            self.last_pick = None;
            self.refresh_scene();
            return;
        };
        let settings = self.cached_document.model_settings().clone();
        let Some(view) = crate::native_snap::SnapView::new(
            self.camera.position(),
            self.camera.target,
            self.camera.up,
            f64::from(self.camera.field_of_view),
            f64::from(self.layout.height),
            self.camera
                .orthographic
                .then_some(f64::from(self.camera.distance)),
        ) else {
            return;
        };
        let Some(tolerance) = crate::native_snap::SnapTolerance::pixels(
            view,
            origin,
            direction,
            settings.snap_radius,
        ) else {
            return;
        };
        let excluded = self.architecture_drag_excluded_target().cloned();
        let geometry_snap = self.session.native_snap_with_tolerance(
            origin,
            direction,
            tolerance,
            excluded.as_ref(),
        );
        let radius = tolerance.world_radius(geometry_snap.map_or(self.camera.target, |s| s.point));
        let geometry_snap =
            self.session
                .native_architecture_plane_snap(origin, direction, geometry_snap);
        let geometry_snap = self.architecture_drag_snap(origin, direction, geometry_snap);
        let preferences = self.session.native_ui_preferences();
        let snap = helpers::snap(
            self.camera,
            (self.layout.width as f32, self.layout.height as f32),
            (x, y),
            origin,
            direction,
            settings.grid_size,
            settings.snap_radius as f32,
            preferences.grid_normal_axis,
            if preferences.show_construction_guides {
                self.session.native_construction_guides()
            } else {
                &[]
            },
            geometry_snap,
        );
        let snap = self.architecture_drag_fallback(origin, direction, snap);
        let point = snap.map(|snap| snap.point);
        self.cursor_snap = snap;
        self.last_pick = point.zip(snap).map(|(point, snap)| PointerPick {
            origin,
            direction,
            radius,
            point,
            snap,
        });
        if self.hotspot_drag.is_none() {
            self.refresh_scene();
        }
    }

    fn dispatch(&mut self, id: &str) {
        if id == "file.open_recent" {
            // The session's Recent Files dialog belongs to the web shell.
            if !self.session.native_home_open() && self.session.native_command_state(id).enabled {
                self.open_menu = Some(title_tools::RECENT_MENU);
            }
            return;
        }
        if home::leaves_home(id) {
            self.session.native_set_home_open(false);
        }
        if id == "paint.set_color" {
            self.session
                .set_native_status("Choose a material in the Materials panel.".into());
            self.dispatch("view.panel.materials.toggle");
            return;
        }
        let Some(command) = MeshcraftApp::command_catalog()
            .into_iter()
            .find(|command| command.id.as_str() == id)
        else {
            return;
        };
        let payload = if id == "object.delete_definition" {
            let Some(id) = self.session.native_selected_prototype() else {
                return;
            };
            CommandPayload {
                values: BTreeMap::from([("definition_id".into(), json!(id.0))]),
                ..Default::default()
            }
        } else if id == "ui.update_preferences" {
            self.session.native_ui_preferences_payload()
        } else if matches!(id, "program.edit" | "program.delete") {
            let mut payload = CommandPayload::default();
            if let Some(program) = self.materials.program.clone() {
                payload
                    .values
                    .insert("id".into(), serde_json::Value::String(program));
            }
            payload
        } else if matches!(
            id,
            "material.add_from_library" | "material.apply_from_library"
        ) {
            let mut payload = CommandPayload::default();
            if let Some(material) = self.materials.library.clone() {
                payload
                    .values
                    .insert("id".into(), serde_json::Value::String(material));
            }
            payload
        } else if matches!(id, "material.apply" | "material.delete") {
            let mut payload = CommandPayload::default();
            payload.values.insert(
                "id".into(),
                serde_json::Value::String(
                    materials::selected_material(
                        &self.cached_document,
                        self.materials.selected.as_deref(),
                    )
                    .id,
                ),
            );
            payload
        } else {
            command_default_payload(&command, &self.cached_document)
        };
        self.dispatch_payload(id, &payload);
    }

    /// Adopt a position/target/fieldOfView pose, as stored by `view.camera.set_pose`.
    fn apply_camera_pose(&mut self, value: &serde_json::Value) {
        let point = |key: &str| -> Option<Vec3> { serde_json::from_value(value[key].clone()).ok() };
        if let (Some(eye), Some(target)) = (point("position"), point("target")) {
            let offset = eye - target;
            self.walking = false;
            self.camera.eye = None;
            self.camera.target = target;
            self.camera.distance = offset.length() as f32;
            self.camera.yaw = offset.x.atan2(offset.z) as f32;
            self.camera.pitch = (offset.y / offset.length()).clamp(-1., 1.).asin() as f32;
            self.camera.up = if self.camera.pitch.abs() > 89_f32.to_radians() {
                Vec3::Z
            } else {
                Vec3::Y
            };
            self.camera.field_of_view = value["fieldOfView"].as_f64().unwrap_or(45.) as f32;
            self.camera.orthographic = false;
            self.bridge.publish_camera(self.camera);
        }
    }

    /// Frame a document that replaced the previous one, or a finished Home import.
    /// Runs before queued automation so a following explicit pose always wins.
    fn sync_document_camera(&mut self) {
        let generation = self.session.document_generation();
        let replaced = self.camera_generation != generation;
        if !replaced && !self.session.native_take_import_fit() {
            return;
        }
        if replaced {
            self.camera_generation = generation;
            self.walking = false;
            self.walk_keys = [false; 7];
            self.camera = OrbitCamera::default();
            if let Some(pose) = self.session.native_take_sample_camera() {
                self.apply_camera_pose(&pose);
                return;
            }
        }
        self.camera.fit(&self.session.native_view_snapshot());
        self.bridge.publish_camera(self.camera);
    }

    fn dispatch_payload(&mut self, id: &str, payload: &CommandPayload) {
        let dispatch = self.session.dispatch_command(id, payload);
        self.apply_command_effects(id, &dispatch);
    }

    fn apply_command_effects(
        &mut self,
        id: &str,
        dispatch: &meshcraft_core::commands::CommandDispatch,
    ) {
        if id == "edit.paste"
            && self.cursor_snap.is_none()
            && dispatch.result.completion == CommandCompletion::Completed
        {
            // With no previous canvas hover, start at the visible camera target rather
            // than an offscreen world origin (e.g. after opening a far-away model).
            self.session.paste_preview_at(Some(self.camera.target));
        }
        if dispatch.accepted {
            match id {
                "app.quit" => self.close_requested = true,
                "view.camera.walkthrough" => {
                    self.walking = true;
                    self.walk_tick = Instant::now();
                    self.camera.orthographic = false;
                    self.camera.up = Vec3::Y;
                    self.session.native_begin_walkthrough(
                        self.camera.position(),
                        (self.camera.target - self.camera.position())
                            .try_normalized(1e-12)
                            .unwrap_or(-Vec3::Z),
                    );
                }
                "view.camera.perspective" | "view.camera.orbit" | "view.orbit" => {
                    self.walking = false;
                    self.walk_keys = [false; 7];
                    self.camera.set_perspective();
                    self.bridge.publish_camera(self.camera);
                }
                id if id == "view.camera.orthographic" || id.starts_with("view.ortho.") => {
                    self.walking = false;
                    self.walk_keys = [false; 7];
                    self.camera.eye = None;
                    self.camera.orthographic = true;
                    let view = id
                        .strip_prefix("view.ortho.")
                        .and_then(crate::viewport::OrthoView::from_id)
                        .unwrap_or(crate::viewport::OrthoView::Top);
                    let (_, up, eye) = view.screen_axes();
                    self.camera.yaw = eye.x.atan2(eye.z) as f32;
                    self.camera.pitch = eye.y.asin() as f32;
                    self.camera.up = up;
                    self.bridge.publish_camera(self.camera);
                }
                "view.camera.set_pose"
                    if dispatch.result.completion == CommandCompletion::Completed =>
                {
                    let value = dispatch.result.outputs["camera"].clone();
                    self.apply_camera_pose(&value);
                }
                "view.camera.reset" => {
                    self.walking = false;
                    self.walk_keys = [false; 7];
                    self.camera = OrbitCamera::default();
                    self.bridge.publish_camera(self.camera);
                }
                "view.frame_document" => {
                    if self.walking {
                        self.camera.set_perspective();
                    }
                    self.walking = false;
                    self.camera.eye = None;
                    self.camera.fit(&self.session.document_snapshot());
                    self.bridge.publish_camera(self.camera);
                }
                _ => {}
            }
        }
        self.session.poll_native_host_work();
        if let Some(request) = self.session.native_take_bake_capture() {
            if let Ok(mut queue) = self.bridge.bakes.lock() {
                queue.push(request);
            }
            self.bridge.request_redraw();
        }
        self.refresh_scene();
    }

    fn update_model_number(&mut self, field: &str, delta: f64) {
        let mut settings = self.cached_document.model_settings().clone();
        match field {
            "unit_size" => settings.unit_size = (settings.unit_size + delta).max(0.001),
            "grid_size" => settings.grid_size = (settings.grid_size + delta).max(0.001),
            "circle_segments" => {
                settings.circle_segments = (f64::from(settings.circle_segments) + delta)
                    .round()
                    .clamp(3.0, 256.0) as u32;
            }
            "snap_radius" => {
                settings.snap_radius = (settings.snap_radius + delta).clamp(0.0, 128.0)
            }
            "arc_max_length" => {
                settings.arc_max_length = (settings.arc_max_length + delta).max(0.001)
            }
            "double_line_size" => {
                settings.double_line_size = (settings.double_line_size + delta).max(0.001)
            }
            "double_line_offset" => settings.double_line_offset += delta,
            _ => return,
        }
        self.dispatch_payload("model.update_settings", &model_settings_payload(&settings));
    }

    fn update_ui_preference(&mut self, field: &str, value: Value) {
        let mut payload = self.session.native_ui_preferences_payload();
        payload.values.insert(field.to_owned(), value);
        self.dispatch_payload("ui.update_preferences", &payload);
    }

    fn toggle_ui_preference(&mut self, field: &str) {
        let preferences = self.session.native_ui_preferences();
        let current = match field {
            "menu_bar_visible" => preferences.menu_bar_visible,
            "ribbon_visible" => preferences.ribbon_visible,
            "left_panel_visible" => preferences.left_panel_visible,
            "show_permanent_grid" => preferences.show_permanent_grid,
            "black_model_lines" => preferences.black_model_lines,
            "show_construction_guides" => preferences.show_construction_guides,
            "auto_collapse_toolbars" => preferences.auto_collapse_toolbars,
            "accordion_settings_panels" => preferences.accordion_settings_panels,
            "toolbar_flow_top_down" => preferences.toolbar_flow_top_down,
            _ => return,
        };
        self.update_ui_preference(field, Value::Bool(!current));
    }

    fn adjust_lighting(&mut self, field: &str, delta: f32) {
        let value = match field {
            "ambient" => &mut self.lighting.ambient,
            "directional" => &mut self.lighting.directional,
            "shadow_strength" => &mut self.lighting.shadow_strength,
            "specular" => &mut self.lighting.specular,
            "depth_bias" => &mut self.lighting.depth_bias,
            "normal_bias" => &mut self.lighting.normal_bias,
            "azimuth" => &mut self.lighting.azimuth,
            "elevation" => &mut self.lighting.elevation,
            _ => return,
        };
        *value = (*value + delta).clamp(
            if field == "azimuth" {
                -180.0
            } else if field == "elevation" {
                5.0
            } else {
                0.0
            },
            match field {
                "azimuth" => 180.0,
                "elevation" => 85.0,
                "depth_bias" => 0.01,
                "normal_bias" => 0.1,
                _ => 1.0,
            },
        );
        self.refresh_scene();
    }

    fn adjust_ui_preference(&mut self, field: &str, delta: i32) {
        let preferences = self.session.native_ui_preferences();
        match field {
            "grid_extent" => {
                let value = (preferences.grid_extent as i32 + delta).clamp(1, 1000) as u32;
                self.update_ui_preference(field, json!(value));
            }
            "toolbar_icon_size" => {
                let sizes = [24_u32, 32, 40, 48];
                let current = sizes
                    .iter()
                    .position(|size| *size == preferences.toolbar_icon_size)
                    .unwrap_or(1) as i32;
                let index = (current + delta).clamp(0, sizes.len() as i32 - 1) as usize;
                self.update_ui_preference(field, json!(sizes[index]));
            }
            "ui_text_scale" => {
                let value = (preferences.ui_text_scale + delta as f32 * 0.1).clamp(0.5, 2.0);
                self.update_ui_preference(field, json!(value));
            }
            _ => {}
        }
    }

    fn viewport_point(&self, position: gpui::Point<gpui::Pixels>, window: &Window) -> (f32, f32) {
        let scale = window.scale_factor();
        (
            f32::from(position.x) * scale - self.layout.x as f32,
            f32::from(position.y) * scale - self.layout.y as f32,
        )
    }

    fn toggle_menu(&mut self, menu: &'static str) {
        self.open_menu = if self.open_menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
    }

    pub(super) fn viewport_input_blocked(&self) -> bool {
        self.command_palette_open
            || self.open_menu.is_some()
            || self.session.native_home_open()
            || self.session.native_document_replacement_prompt().is_some()
    }

    fn pointer_down(
        &mut self,
        button: gpui::MouseButton,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) {
        if self.viewport_input_blocked() {
            return;
        }
        if matches!(button, gpui::MouseButton::Right | gpui::MouseButton::Middle)
            && self.cursor_in_viewport(x, y)
        {
            self.camera_drag = Some((button, x, y));
        } else if button == gpui::MouseButton::Left && self.cursor_in_viewport(x, y) {
            self.update_pointer(x, y);
            if self.begin_texture_edit(x, y)
                || self.begin_architecture_drag(x, y, modifiers)
                || self.begin_hotspot_drag(x, y, modifiers)
            {
                return;
            }
            self.selection_gesture = Some(SelectionGesture {
                start: (x, y),
                modifiers: egui::Modifiers {
                    alt: modifiers.alt,
                    ctrl: modifiers.control,
                    shift: modifiers.shift,
                    mac_cmd: modifiers.platform,
                    command: modifiers.secondary(),
                },
            });
            self.selection_cursor = Some((x, y));
            self.refresh_scene();
        }
    }

    fn pointer_move(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
        pressed: Option<gpui::MouseButton>,
    ) {
        if self.viewport_input_blocked() {
            return;
        }
        if let Some((button, last_x, last_y)) = self.camera_drag {
            if pressed == Some(button) {
                let dx = x - last_x;
                let dy = y - last_y;
                if self.walking {
                    self.session.native_walkthrough_drag(
                        dx,
                        dy,
                        modifiers.shift || button == gpui::MouseButton::Middle,
                    );
                    let (eye, forward) = self.session.native_step_walkthrough(0., [false; 7]);
                    self.camera.eye = Some(eye);
                    self.camera.target = eye + forward * f64::from(self.camera.distance);
                    self.bridge.publish_camera(self.camera);
                } else if modifiers.shift || button == gpui::MouseButton::Middle {
                    self.pan_camera(dx, dy);
                } else {
                    self.camera.orbit_by_drag(dx, dy);
                    self.bridge.publish_camera(self.camera);
                }
                self.camera_drag = Some((button, x, y));
            } else {
                self.camera_drag = None;
            }
        }
        if let Some(gesture) = self.selection_gesture.as_mut() {
            self.selection_cursor = Some((x, y));
            let dx = x - gesture.start.0;
            let dy = y - gesture.start.1;
            if dx.abs() + dy.abs() > 3.0 {
                // Keep the original corner. The release handler determines window/crossing
                // direction from the unnormalized endpoints.
            }
        }
        self.update_pointer(x, y);
        self.update_hotspot_drag(x, y);
        self.update_architecture_drag(x, y);
        self.update_texture_edit(x, y);
    }

    fn pointer_up(&mut self, button: gpui::MouseButton, x: f32, y: f32) {
        if self.viewport_input_blocked() {
            return;
        }
        if matches!(button, gpui::MouseButton::Right | gpui::MouseButton::Middle) {
            if self
                .camera_drag
                .is_some_and(|(active, _, _)| active == button)
            {
                self.camera_drag = None;
            }
            return;
        }
        if button != gpui::MouseButton::Left {
            return;
        }
        if self.hotspot_drag.is_some() {
            self.update_pointer(x, y);
            self.update_hotspot_drag(x, y);
        }
        if self.texture_edit_active() {
            self.update_pointer(x, y);
            self.update_texture_edit(x, y);
        }
        if self.finish_texture_edit()
            || self.finish_architecture_drag()
            || self.finish_hotspot_drag()
        {
            return;
        }
        let Some(gesture) = self.selection_gesture.take() else {
            return;
        };
        self.selection_cursor = None;
        let start = gesture.start;
        let dx = x - start.0;
        let dy = y - start.1;
        if !self.session.native_pointer_tool_active() && (dx * dx + dy * dy).sqrt() >= 4.0 {
            let crossing = dx < 0.0;
            let targets = selection_region_in_context(
                &self.cached_document,
                self.camera,
                (self.layout.width as f32, self.layout.height as f32),
                start,
                (x, y),
                crossing,
                &self.session.native_edit_context(),
            );
            let mode = if gesture.modifiers.ctrl || gesture.modifiers.mac_cmd {
                SelectionMode::Remove
            } else if gesture.modifiers.shift {
                SelectionMode::Add
            } else {
                SelectionMode::Replace
            };
            self.session
                .apply_native_selection_region(targets, crossing, mode);
        } else {
            if !self.session.native_pointer_tool_active() {
                let mut target = annotations::hit(self, x, y).or_else(|| {
                    self.last_pick.and_then(|pick| {
                        self.session
                            .pick_native_target(pick.origin, pick.direction, pick.radius)
                    })
                });
                if gesture.modifiers.alt
                    && let Some(target) = target.as_mut()
                    && !target.occurrence.is_scene_root()
                {
                    target.entity = SelectedEntity::Occurrence;
                }
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |value| value.as_millis() as u64);
                self.session.handle_native_selection_click(
                    target,
                    gesture.modifiers,
                    now,
                    ModelVec2::new(f64::from(x), f64::from(y)),
                );
            } else if let Some(pick) = self.last_pick {
                let target =
                    self.session
                        .pick_native_target(pick.origin, pick.direction, pick.radius);
                self.session
                    .handle_native_world_pick(pick.point, Some(pick.snap), target);
            }
        }
        self.session.poll_native_host_work();
        if let Some(request) = self.session.native_take_bake_capture() {
            if let Ok(mut queue) = self.bridge.bakes.lock() {
                queue.push(request);
            }
            self.bridge.request_redraw();
        }
        self.refresh_scene();
    }

    fn cursor_in_viewport(&self, x: f32, y: f32) -> bool {
        x >= 0.0 && y >= 0.0 && x < self.layout.width as f32 && y < self.layout.height as f32
    }

    fn pan_camera(&mut self, dx: f32, dy: f32) {
        let position = self.camera.position();
        let forward = (self.camera.target - position)
            .try_normalized(1.0e-12)
            .unwrap_or(Vec3::new(0.0, -1.0, 0.0));
        let right = forward
            .cross(self.camera.up)
            .try_normalized(1.0e-12)
            .unwrap_or(Vec3::X);
        let up = right
            .cross(forward)
            .try_normalized(1.0e-12)
            .unwrap_or(Vec3::Y);
        let scale = f64::from(self.camera.distance * 0.0009375);
        let delta = (right * (-f64::from(dx)) + up * f64::from(dy)) * scale;
        self.camera.target += delta;
        self.bridge.publish_camera(self.camera);
    }

    fn zoom_camera(&mut self, steps: f32) {
        if self.walking {
            self.session.native_walkthrough_scroll(steps);
            let (eye, forward) = self.session.native_step_walkthrough(0., [false; 7]);
            self.camera.eye = Some(eye);
            self.camera.target = eye + forward * f64::from(self.camera.distance);
            self.bridge.publish_camera(self.camera);
            return;
        }
        self.camera.distance = (self.camera.distance * (-steps * 0.12).exp()).clamp(0.25, 1.0e6);
        self.bridge.publish_camera(self.camera);
    }

    fn wheel_camera(&mut self, steps: f32, modifiers: gpui::Modifiers) {
        let steps = wheel_zoom_steps(steps, modifiers);
        if modifiers.shift {
            let previous = self.camera.position();
            self.camera.travel_by_wheel(steps);
            if self.walking {
                self.session
                    .native_travel_walkthrough(self.camera.position() - previous);
            }
            self.bridge.publish_camera(self.camera);
        } else {
            self.zoom_camera(steps);
        }
    }

    fn shortcut(&mut self, event: &gpui::KeyDownEvent) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let modifiers = event.keystroke.modifiers;
        if self.walking
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !self.viewport_input_blocked()
            && let Some(index) = walk_key(&key)
        {
            if !self.walk_keys.iter().any(|key| *key)
                && !self.session.native_walkthrough_animating()
            {
                self.walk_tick = Instant::now();
            }
            self.walk_keys[index] = true;
            return;
        }
        if key == "escape" {
            self.open_menu = None;
            self.command_palette_open = false;
            self.camera_drag = None;
            self.selection_gesture = None;
            self.selection_cursor = None;
            let architecture_drag = self.architecture.drag.take().is_some();
            let texture_drag = self.cancel_texture_drag();
            if self.hotspot_drag.take().is_none() && !architecture_drag && !texture_drag {
                self.session.handle_native_escape();
            }
            self.cursor_snap = None;
            self.last_pick = None;
            self.refresh_scene();
        } else if !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && self.open_menu.is_none()
            && !self.command_palette_open
            && (event
                .keystroke
                .key_char
                .as_deref()
                .is_some_and(|text| self.session.append_tool_numeric_text(text))
                || self.session.handle_native_tool_key(&key, modifiers.shift))
        {
            self.refresh_scene();
        } else if !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && self.open_menu.is_none()
            && !self.command_palette_open
            && (key == "g" || key == "t")
        {
            self.dispatch(if key == "g" {
                "view.grid_guide"
            } else {
                "view.axis_guide"
            });
        } else if modifiers.control && modifiers.shift && key == "p" {
            self.toggle_command_palette();
        } else if self.command_palette_open || self.open_menu.is_some() {
        } else if key == "delete" {
            if let Some(id) = self
                .session
                .native_selected_prototype()
                .filter(|_| self.session.native_selection_targets().is_empty())
            {
                let payload = CommandPayload {
                    values: BTreeMap::from([("definition_id".into(), serde_json::json!(id.0))]),
                    ..Default::default()
                };
                self.dispatch_payload("object.delete_definition", &payload);
            } else {
                self.dispatch("edit.delete_selection");
            }
        } else if (modifiers.control || modifiers.platform) && key == "c" {
            self.dispatch(if modifiers.shift {
                "edit.copy_as_script"
            } else {
                "edit.copy_selection"
            });
        } else if (modifiers.control || modifiers.platform) && key == "x" {
            self.dispatch("edit.cut_selection");
        } else if (modifiers.control || modifiers.platform) && key == "v" {
            self.dispatch(if modifiers.shift {
                "edit.paste_in_place"
            } else {
                "edit.paste"
            });
        } else if modifiers.control && key == "z" {
            self.dispatch("edit.undo");
        } else if modifiers.control && key == "y" {
            self.dispatch("edit.redo");
        }
    }
}

fn walk_key(key: &str) -> Option<usize> {
    match key {
        "w" | "up" => Some(0),
        "s" | "down" => Some(1),
        "a" | "left" => Some(2),
        "d" | "right" => Some(3),
        "e" | "pageup" => Some(4),
        "q" | "pagedown" => Some(5),
        "space" => Some(6),
        _ => None,
    }
}

fn palette_label(command: &CommandDescriptor) -> String {
    let category = command
        .presentation
        .menu_path
        .get(1)
        .unwrap_or(&command.category);
    format!("{category} > {}", command_label(command))
}

fn palette_matches(command: &CommandDescriptor, query: &str) -> bool {
    let searchable = format!(
        "{} {} {} {} {}",
        palette_label(command),
        command.category,
        command.id.as_str(),
        command.presentation.palette_path,
        command.keywords.join(" ")
    )
    .to_lowercase();
    query
        .split_whitespace()
        .all(|word| searchable.contains(&word.to_lowercase()))
}

fn palette_commands(catalog: Vec<CommandDescriptor>, query: &str) -> Vec<CommandDescriptor> {
    let mut commands = catalog
        .into_iter()
        .filter(|c| palette_matches(c, query))
        .collect::<Vec<_>>();
    commands.sort_by_key(|c| (palette_label(c).to_lowercase(), c.id.as_str().to_owned()));
    commands
}

fn palette_next(current: usize, count: usize, key: &str) -> usize {
    let last = count.saturating_sub(1);
    match key {
        "up" => current.saturating_sub(1).min(last),
        "down" => (current + 1).min(last),
        _ => current.min(last),
    }
}

fn application_title(path: Option<&str>) -> String {
    let file = path.map(|path| {
        let path = std::path::Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        }
    });
    format!(
        "Meshcraft {} {}",
        env!("CARGO_PKG_VERSION"),
        file.as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Untitled".into())
    )
}

fn command_icon(command: &CommandDescriptor) -> Option<Arc<RenderImage>> {
    command
        .presentation
        .icon_key
        .as_deref()
        .and_then(crate::assets::gpui_icon)
        .or_else(|| crate::assets::gpui_icon(command.id.as_str()))
}
fn labeled_command(
    label: impl Into<SharedString>,
    icon: Option<Arc<RenderImage>>,
    width: f32,
) -> gpui::AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(7.))
        .w(px(width))
        .min_w(px(0.))
        .text_align(gpui::TextAlign::Left)
        .when_some(icon, |row, icon| {
            row.child(img(ImageSource::Render(icon)).size(px(20.)).flex_none())
        })
        .child(div().flex_1().min_w(px(0.)).truncate().child(label.into()))
        .into_any_element()
}

fn viewport_physical_rect(
    width: f32,
    height: f32,
    scale: f32,
    menu_bar_visible: bool,
    ribbon_visible: bool,
    left_panel_visible: bool,
    left_panel_width: f32,
) -> ViewportLayout {
    use layout::{RIGHT_PANEL_WIDTH as RIGHT_PANEL, STATUS_HEIGHT as STATUS};
    let header = layout::TITLE_BAR_HEIGHT
        + if menu_bar_visible {
            layout::MENU_HEIGHT
        } else {
            0.
        }
        + if ribbon_visible {
            layout::HEADER_HEIGHT - layout::MENU_HEIGHT
        } else {
            0.
        };
    let left = if left_panel_visible {
        left_panel_width
    } else {
        0.
    };
    ViewportLayout {
        x: (left * scale).round() as i32,
        y: (header * scale).round() as i32,
        width: ((width - left - RIGHT_PANEL).max(1.0) * scale)
            .round()
            .max(1.0) as u32,
        height: ((height - header - STATUS).max(1.0) * scale)
            .round()
            .max(1.0) as u32,
        scale,
    }
}

fn publish_layout(
    bridge: &ViewportBridge,
    window: &Window,
    preferences: &crate::app::NativeUiPreferences,
) -> ViewportLayout {
    let size = window.viewport_size();
    let layout = viewport_physical_rect(
        f32::from(size.width),
        f32::from(size.height),
        window.scale_factor(),
        preferences.menu_bar_visible,
        preferences.ribbon_visible,
        preferences.left_panel_visible,
        preferences.left_panel_width,
    );
    bridge.publish_layout(layout);
    layout
}

fn selection_region_in_context(
    document: &Document,
    camera: OrbitCamera,
    size: (f32, f32),
    start: (f32, f32),
    end: (f32, f32),
    crossing: bool,
    context: &EditContext,
) -> Vec<SelectionTarget> {
    let region = [
        start.0.min(end.0),
        start.1.min(end.1),
        start.0.max(end.0),
        start.1.max(end.1),
    ];
    let mut selected = Vec::new();
    let mut contained_owners = BTreeMap::<SelectionTarget, bool>::new();
    let Ok(occurrences) = document.scene_geometry_refs() else {
        return selected;
    };
    for occurrence in occurrences {
        let Some(resolved) = document.resolve_occurrence(&occurrence) else {
            continue;
        };
        let Some(geometry) = document.effective_geometry(&occurrence) else {
            continue;
        };
        let mut projected_vertices =
            std::collections::BTreeMap::<VertexId, Option<(f32, f32)>>::new();
        for vertex in geometry.vertices.values() {
            projected_vertices.insert(
                vertex.id,
                project_point(
                    camera,
                    size,
                    resolved.world_transform.transform_point(vertex.position),
                ),
            );
        }
        let object_points = projected_vertices
            .values()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        let active_depth = match context {
            EditContext::Occurrence(active) => active.path.len(),
            _ if document
                .scene_container_occurrence()
                .is_some_and(|root| occurrence.path.starts_with(&root.path)) =>
            {
                1
            }
            _ => 0,
        };
        if occurrence.path.len() > active_depth
            && document.is_object_occurrence(&occurrence)
            && !object_points.is_empty()
        {
            let bounds = projected_bounds(&object_points);
            let selected_object = if crossing {
                rects_intersect(bounds, region)
            } else {
                rect_contains(region, bounds[0], bounds[1])
                    && rect_contains(region, bounds[2], bounds[3])
            };
            if selected_object {
                selected.push(SelectionTarget {
                    occurrence: occurrence.clone(),
                    entity: SelectedEntity::Occurrence,
                });
            }
            continue; // A closed instance is atomic even when the region crosses only part of it.
        }
        for segment in geometry.segments.values() {
            let target = SelectionTarget {
                occurrence: occurrence.clone(),
                entity: meshcraft_core::document::architecture::semantic_entity(
                    &segment.extensions,
                )
                .unwrap_or(SelectedEntity::Segment(segment.id)),
            };
            let points = segment.endpoints.map(|reference| {
                geometry.vertex_position(reference).and_then(|point| {
                    project_point(
                        camera,
                        size,
                        resolved.world_transform.transform_point(point),
                    )
                })
            });
            accumulate_owner_containment(&mut contained_owners, &target, &points, region, crossing);
            let [Some(a), Some(b)] = points else {
                continue;
            };
            let hit = if crossing {
                segment_intersects_rect(a, b, region)
            } else {
                rect_contains(region, a.0, a.1) && rect_contains(region, b.0, b.1)
            };
            if hit {
                selected.push(target);
            }
        }
        for triangle in geometry.triangles.values() {
            let target = SelectionTarget {
                occurrence: occurrence.clone(),
                entity: meshcraft_core::document::architecture::semantic_entity(
                    &triangle.extensions,
                )
                .unwrap_or(SelectedEntity::Triangle(triangle.id)),
            };
            let projected = triangle.vertices.map(|reference| {
                geometry.vertex_position(reference).and_then(|point| {
                    project_point(
                        camera,
                        size,
                        resolved.world_transform.transform_point(point),
                    )
                })
            });
            accumulate_owner_containment(
                &mut contained_owners,
                &target,
                &projected,
                region,
                crossing,
            );
            let Some(points) = projected.into_iter().collect::<Option<Vec<_>>>() else {
                continue;
            };
            let hit = if crossing {
                triangle_intersects_rect([points[0], points[1], points[2]], region)
            } else {
                points
                    .iter()
                    .all(|point| rect_contains(region, point.0, point.1))
            };
            if hit {
                selected.push(target);
            }
        }
    }
    for annotation in document.annotations() {
        let mut points = annotation
            .edges
            .iter()
            .flatten()
            .copied()
            .chain([annotation.position])
            .filter_map(|p| project_point(camera, size, p))
            .collect::<Vec<_>>();
        if let Some([x0, y0, x1, y1]) = annotations::label_rect(&annotation, camera, size) {
            points.extend([(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
        }
        if points.is_empty() {
            continue;
        }
        let hit = if crossing {
            points.iter().any(|p| rect_contains(region, p.0, p.1))
                || points
                    .windows(2)
                    .any(|p| segment_intersects_rect(p[0], p[1], region))
        } else {
            points.iter().all(|p| rect_contains(region, p.0, p.1))
        };
        if hit {
            selected.push(annotation.target);
        }
        points.clear();
    }
    for handle in hotspots::handles(document, context, &[]) {
        let authored = match context {
            EditContext::Document => {
                handle.occurrence.is_scene_root()
                    || document.scene_container_occurrence().as_ref() == Some(&handle.occurrence)
            }
            EditContext::Occurrence(active) => &handle.occurrence == active,
            EditContext::Definition(id) => document
                .resolve_occurrence(&handle.occurrence)
                .is_some_and(|r| r.definition.id == *id),
        };
        if !authored {
            continue;
        }
        if let Some((x, y)) = project_point(camera, size, handle.world)
            && rect_contains(region, x, y)
        {
            selected.push(SelectionTarget {
                occurrence: handle.occurrence,
                entity: SelectedEntity::SemanticHandle {
                    kind: meshcraft_core::selection::SelectionKind::Hotspot,
                    id: handle.hotspot.id,
                },
            });
        }
    }
    selected.sort();
    selected.dedup();
    selected.retain(|target| contained_owners.get(target).copied().unwrap_or(true));
    selected
}

// Accumulate containment from realized facets once. Re-tessellating an owner for
// every matching facet makes marquee selection quadratic in generated geometry.
fn accumulate_owner_containment(
    owners: &mut BTreeMap<SelectionTarget, bool>,
    target: &SelectionTarget,
    points: &[Option<(f32, f32)>],
    region: [f32; 4],
    crossing: bool,
) {
    if crossing
        || !matches!(target.entity, SelectedEntity::SemanticHandle { kind, .. }
        if meshcraft_core::document::architecture::field(kind).is_some())
    {
        return;
    }
    let contained = points
        .iter()
        .all(|p| p.is_some_and(|(x, y)| rect_contains(region, x, y)));
    owners
        .entry(target.clone())
        .and_modify(|inside| *inside &= contained)
        .or_insert(contained);
}

fn project_point(camera: OrbitCamera, size: (f32, f32), point: Vec3) -> Option<(f32, f32)> {
    let position = camera.position();
    let forward = (camera.target - position).try_normalized(1.0e-12)?;
    let right = forward.cross(camera.up).try_normalized(1.0e-12)?;
    let up = right.cross(forward).try_normalized(1.0e-12)?;
    let relative = point - position;
    let depth = relative.dot(forward);
    if depth <= 1.0e-6 {
        return None;
    }
    let tangent = (camera.field_of_view.to_radians() * 0.5).tan() as f64;
    let aspect = f64::from(size.0 / size.1.max(1.0));
    let scale = if camera.orthographic {
        f64::from(camera.distance)
    } else {
        depth
    };
    let x = relative.dot(right) / (scale * tangent * aspect);
    let y = relative.dot(up) / (scale * tangent);
    Some((
        ((x + 1.0) * 0.5 * f64::from(size.0)) as f32,
        ((1.0 - y) * 0.5 * f64::from(size.1)) as f32,
    ))
}

fn projected_bounds(points: &[(f32, f32)]) -> [f32; 4] {
    [
        points
            .iter()
            .map(|point| point.0)
            .fold(f32::INFINITY, f32::min),
        points
            .iter()
            .map(|point| point.1)
            .fold(f32::INFINITY, f32::min),
        points
            .iter()
            .map(|point| point.0)
            .fold(f32::NEG_INFINITY, f32::max),
        points
            .iter()
            .map(|point| point.1)
            .fold(f32::NEG_INFINITY, f32::max),
    ]
}

fn rect_contains(rect: [f32; 4], x: f32, y: f32) -> bool {
    x >= rect[0] && x <= rect[2] && y >= rect[1] && y <= rect[3]
}
fn rects_intersect(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

fn segment_intersects_rect(a: (f32, f32), b: (f32, f32), rect: [f32; 4]) -> bool {
    if rect_contains(rect, a.0, a.1) || rect_contains(rect, b.0, b.1) {
        return true;
    }
    let corners = [
        (rect[0], rect[1]),
        (rect[2], rect[1]),
        (rect[2], rect[3]),
        (rect[0], rect[3]),
    ];
    (0..4).any(|index| segments_intersect(a, b, corners[index], corners[(index + 1) % 4]))
}

fn segments_intersect(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) -> bool {
    fn orient(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
        (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
    }
    let ab_c = orient(a, b, c);
    let ab_d = orient(a, b, d);
    let cd_a = orient(c, d, a);
    let cd_b = orient(c, d, b);
    ab_c * ab_d <= 0.0 && cd_a * cd_b <= 0.0
}

fn triangle_intersects_rect(triangle: [(f32, f32); 3], rect: [f32; 4]) -> bool {
    triangle
        .iter()
        .any(|point| rect_contains(rect, point.0, point.1))
        || (0..4).any(|index| {
            let a = (
                if index < 2 { rect[0] } else { rect[2] },
                if index == 0 || index == 3 {
                    rect[1]
                } else {
                    rect[3]
                },
            );
            point_in_triangle(a, triangle)
        })
        || (0..3)
            .any(|index| segment_intersects_rect(triangle[index], triangle[(index + 1) % 3], rect))
}

fn point_in_triangle(point: (f32, f32), triangle: [(f32, f32); 3]) -> bool {
    let [a, b, c] = triangle;
    let ab = (b.0 - a.0) * (point.1 - a.1) - (b.1 - a.1) * (point.0 - a.0);
    let bc = (c.0 - b.0) * (point.1 - b.1) - (c.1 - b.1) * (point.0 - b.0);
    let ca = (a.0 - c.0) * (point.1 - c.1) - (a.1 - c.1) * (point.0 - c.0);
    (ab >= 0.0 && bc >= 0.0 && ca >= 0.0) || (ab <= 0.0 && bc <= 0.0 && ca <= 0.0)
}

fn model_settings_payload(settings: &ModelSettings) -> CommandPayload {
    let mut payload = CommandPayload::default();
    if let Ok(Value::Object(values)) = serde_json::to_value(settings) {
        payload.values = values.into_iter().collect();
    }
    payload
}

fn command_default_payload(command: &CommandDescriptor, document: &Document) -> CommandPayload {
    let mut payload = CommandPayload::default();
    match command.id.as_str() {
        "geometry.add_cuboid" => {
            payload
                .values
                .insert("dimensions".into(), json!([2.0, 2.0, 2.0]));
            payload
                .values
                .insert("origin".into(), json!([0.0, 0.0, 0.0]));
            return payload;
        }
        "model.update_settings" => return model_settings_payload(document.model_settings()),
        "object.array_selection" => {
            payload.values.insert("count".into(), json!(2));
            payload.values.insert("spacing".into(), json!(2.0));
        }
        "object.create_from_selection" => {
            payload.values.insert("name".into(), json!("Object"));
        }
        "paint.set_color" => {
            payload.values.insert("red".into(), json!(210));
            payload.values.insert("green".into(), json!(210));
            payload.values.insert("blue".into(), json!(210));
            payload.values.insert("alpha".into(), json!(255));
        }
        _ => {}
    }
    for parameter in &command.parameters {
        if payload.values.contains_key(&parameter.name) || !parameter.required {
            continue;
        }
        let value = match parameter.value_type {
            CommandValueType::Boolean => Value::Bool(false),
            CommandValueType::Integer => json!(1),
            CommandValueType::Number => json!(1.0),
            CommandValueType::String => Value::String(String::new()),
            CommandValueType::Array => Value::Array(Vec::new()),
            CommandValueType::Object => Value::Object(Default::default()),
            CommandValueType::Any => Value::Null,
        };
        payload.values.insert(parameter.name.clone(), value);
    }
    payload
}

fn command_button_id(area: &str, command: &CommandDescriptor) -> SharedString {
    format!("{area}/{}", command.id.as_str()).into()
}

fn command_enabled(session: &MeshcraftApp, command: &CommandDescriptor) -> bool {
    session.native_command_state(command.id.as_str()).enabled
        && match command.id.as_str() {
            "object.delete_definition" => session.native_selected_prototype().is_some(),
            "object.delete_unused_definition"
            | "selection.update_display"
            | "view.camera.set_pose" => false,
            _ => true,
        }
}

fn command_label(command: &CommandDescriptor) -> &str {
    command.label.rsplit("> ").next().unwrap_or(&command.label)
}

fn ribbon_command_for_key<'a>(
    key: &str,
    catalog: &'a [CommandDescriptor],
) -> Option<&'a CommandDescriptor> {
    if let Some(command) = catalog.iter().find(|command| command.id.as_str() == key) {
        return Some(command);
    }
    let ids: &[&str] = match key {
        "line" => &["tool.builtin.line", "tool.line"],
        "point" => &["tool.builtin.point"],
        "polyline" => &["tool.builtin.polyline"],
        "construction-polyline" => &["tool.builtin.construction_line"],
        "double-line" => &["tool.builtin.double_line"],
        "meshed-double-line" => &["tool.builtin.ribbon_3d"],
        "closed-mesh" => &["tool.builtin.mesh"],
        "rectangle" => &["tool.builtin.rectangle", "tool.rectangle"],
        "circle" => &["tool.builtin.circle"],
        "arc" => &["tool.builtin.arc"],
        "hotspot" => &["hotspot.begin_placement"],
        "add-hotspot" => &["hotspot.add"],
        "attach-selection" => &["hotspot.attach"],
        "select-attached" => &["hotspot.select_attached"],
        "pick-reference" => &["hotspot.reference"],
        "clear-reference" => &["hotspot.clear_reference"],
        "delete-hotspot" => &["hotspot.delete"],
        "select" | "window-select" | "select-operator" => &["tool.select"],
        "move" => &["tool.builtin.move"],
        "copy" => &["edit.copy_selection"],
        "cut" => &["edit.cut_selection"],
        "paste" => &["edit.paste"],
        "paste-in-place" => &["edit.paste_in_place"],
        "copy-as-script" => &["edit.copy_as_script"],
        "move-copy" => &["tool.move_copy"],
        "rotate-3d" => &["tool.builtin.rotate", "tool.builtin.rotate_2"],
        "rotate-copy-3d" | "rotate-copy" => &["tool.rotate_copy"],
        "scale" => &["tool.builtin.scale"],
        "squash" => &["tool.squash"],
        "stretch" => &["tool.builtin.stretch"],
        "extrude" => &["tool.builtin.push_pull", "tool.builtin.extrude_swipe"],
        "flip-faces" | "flip" => &["geometry.flip_selection"],
        "mirror" => &["tool.mirror"],
        "fill-loops" => &["geometry.fill_loops"],
        "solid-union" => &["tool.builtin.solid_union"],
        "solid-difference" => &["tool.builtin.solid_subtraction"],
        "solid-intersection" => &["tool.builtin.solid_intersection"],
        "planar-section" => &["tool.builtin.plane_section"],
        "make-object" | "create-object" => &["object.create_from_selection"],
        "edit-object" | "edit-definition" => &["selection.edit_object"],
        "exit-object" => &["selection.exit_context"],
        "place-object" => &["object.place_selected_definition"],
        "explode-object" | "explode" => &["object.explode_selection"],
        "bake-shader" => &["object.bake_to_shader"],
        "bake-mesh" => &["object.bake_to_mesh"],
        "array" => &["object.array_selection"],
        "dimension" => &["tool.builtin.linear_dimension"],
        "text" => &["tool.builtin.text"],
        "leader" => &["tool.leader"],
        "wall" => &["tool.builtin.arch_wall"],
        "slab" => &["tool.builtin.arch_slab"],
        "freeform-slab" => &["tool.arch_slab_freeform"],
        "add-hole" => &["tool.builtin.arch_add_hole"],
        "stair" => &["tool.builtin.arch_stair"],
        "frame" => &[
            "tool.builtin.arch_window_frame",
            "tool.builtin.arch_door_frame",
        ],
        "door" => &["tool.builtin.arch_door_frame"],
        "window" => &["tool.builtin.arch_window_frame"],
        "cuboid" => &["tool.cuboid"],
        "sphere" => &["tool.builtin.primitive_sphere"],
        "cylinder" => &["tool.builtin.primitive_cylinder"],
        "cone" => &["tool.builtin.primitive_cone"],
        "voxel" | "voxel-edit" => &["tool.builtin.voxel"],
        "voxel-fill" => &["tool.builtin.voxel_volume"],
        "pipe" | "plumbing" => &["tool.builtin.hvac_plumbing"],
        "duct" | "ventilation" => &["tool.builtin.hvac_ventilation"],
        "distance" | "distance-operator" => &["tool.distance"],
        "random-offset" => &["tool.builtin.random_offset"],
        "surface-array" => &["tool.builtin.random_surface_array"],
        "mesh-intersection" => &["tool.builtin.mesh_intersection"],
        "offset" => &["tool.builtin.line_offset"],
        "sweep" => &[
            "tool.builtin.extrude_swipe",
            "tool.builtin.extrude_swipe_3d",
        ],
        "planar-regularize" => &["tool.builtin.mesh_regularize"],
        "surface-remesh" => &["tool.builtin.surface_remesh"],
        "linear-array" => &["tool.builtin.copy_multiple"],
        "planar-array" => &["tool.builtin.planar_translate_multiple"],
        "spatial-array" => &["tool.builtin.volumetric_translate_multiple"],
        "rotational-array" => &["tool.builtin.rotational_array"],
        "helical-array" => &["tool.builtin.helical_array"],
        "orbit" => &["view.orbit"],
        "pan" | "zoom" => &[],
        "fit-model" => &["view.frame_document"],
        "reset-camera" => &["view.camera.reset"],
        "front-view" => &["view.ortho.front"],
        "top-view" => &["view.ortho.top"],
        "perspective" => &["view.camera.perspective"],
        "walkthrough" => &["view.camera.walkthrough"],
        "orthographic" => &["view.camera.orthographic"],
        "permanent-grid" => &["view.grid.toggle"],
        "guides" => &["view.guides.toggle"],
        "grid-guide" => &["view.grid_guide"],
        "axis-guide" => &["view.axis_guide"],
        "selection-info" => &["view.selection"],
        "object-info" => &["view.object_info"],
        "objects" => &["view.objects"],
        "architecture-settings" => &["view.architecture_settings"],
        "hvac-settings" => &["view.hvac_settings"],
        "hotspot-settings" => &["view.hotspot_settings"],
        "shader-settings" => &["view.panel.shaders.toggle"],
        "realtime-render" | "ray-trace" => &["render.raytrace"],
        "global-illumination" => &["render.global_illumination"],
        "stop-render" => &["render.stop"],
        "save-render" => &["render.save"],
        "new" => &["file.new"],
        "open" => &["file.open"],
        "save" => &["file.save"],
        "save-as" => &["file.save_as"],
        "recent-projects" | "recent-files" => &["file.open_recent"],
        "exit" => &["app.quit"],
        "undo" => &["edit.undo"],
        "redo" => &["edit.redo"],
        "delete" => &["edit.delete_selection"],
        "import-objects" => &["object.import_scene"],
        "reference-object" => &["object.reference_scene"],
        "refresh-object" => &["object.refresh_reference"],
        "import-mesh" => &["import.mesh"],
        "export" | "export-mesh" => &["export.mesh"],
        "export-ifc" => &["export.ifc_model"],
        "model-settings" | "settings-panel" => &["view.model_settings"],
        "ui-settings" => &["view.panel.ui_settings.toggle"],
        "mcp-settings" => &["view.panel.mcp.toggle"],
        "selection-panel" => &["view.selection"],
        "object-panel" => &["view.object_info"],
        "reset-layout" => &["view.workspace.reset_layout"],
        "tutorials" => &["view.panel.tutorials.toggle"],
        "about-meshcraft" => &["help.about"],
        _ => return None,
    };
    ids.iter()
        .find_map(|id| catalog.iter().find(|command| command.id.as_str() == *id))
}

impl Render for MeshcraftShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        workspace_controls::forget_panel_controls(self);
        if let Some(text) = self.session.native_take_clipboard_write() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        if self.close_requested {
            window.remove_window();
            cx.quit();
        }
        if !self.host_watch_started {
            self.host_watch_started = true;
            cx.spawn_in(window, async move |shell, cx| {
                loop {
                    gpui::Timer::after(Duration::from_millis(16)).await;
                    if shell
                        .update(cx, |this, cx| {
                            if this.walking
                                && (this.walk_keys.iter().any(|key| *key)
                                    || this.session.native_walkthrough_animating())
                            {
                                cx.notify();
                            }
                            let revision = this.session.document_revision();
                            let status = this.session.status_text().to_owned();
                            this.session.poll_native_host_work();
                            this.sync_document_camera();
                            if automation::poll(this) {
                                cx.notify();
                            }
                            home::tick(this);
                            if thumbnails::tick(this) | material_thumbnails::tick(this) {
                                cx.notify();
                            }
                            if materials::tick(this, cx) {
                                cx.notify();
                            }
                            if scripts::tick(this) {
                                this.refresh_scene();
                                cx.notify();
                            }
                            if revision != this.session.document_revision()
                                || status != this.session.status_text()
                            {
                                this.refresh_scene();
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        if self.walking {
            let now = Instant::now();
            let dt = now.duration_since(self.walk_tick).as_secs_f64();
            self.walk_tick = now;
            if !window.is_window_active()
                || !self.focus.is_focused(window)
                || self.viewport_input_blocked()
                || self.settings.active.is_some()
            {
                self.walk_keys = [false; 7];
            }
            let (eye, forward) = self.session.native_step_walkthrough(dt, self.walk_keys);
            self.walk_keys[6] = false;
            self.camera.eye = Some(eye);
            self.camera.target = eye + forward * f64::from(self.camera.distance);
            self.bridge.publish_camera(self.camera);
        }
        workspace_controls::prepare(self, window, cx);
        let mut preferences = self.session.native_ui_preferences();
        preferences.left_panel_width = self.workspace_controls.width;
        let old_scale = self.layout.scale;
        self.layout = publish_layout(&self.bridge, window, &preferences);
        if self.layout.scale != old_scale {
            self.refresh_scene();
        }
        if self.open_menu.is_some_and(|menu| {
            menu != title_tools::RECENT_MENU
                && (!preferences.menu_bar_visible
                    || !preferences
                        .menu_visibility
                        .get(menu)
                        .copied()
                        .unwrap_or(true))
        }) {
            self.open_menu = None;
        }
        let rem = px(16.0 * self.session.native_ui_preferences().ui_text_scale);
        if cx.global::<Theme>().font_size != rem {
            cx.global_mut::<Theme>().font_size = rem;
        }
        if window.rem_size() != rem {
            window.set_rem_size(rem);
        }
        self.session.poll_native_host_work();
        self.sync_texture_edit();
        self.sync_document_camera();
        let title = application_title(self.session.current_project_path().as_deref());
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }

        if let Some(request) = self.session.native_take_bake_capture() {
            if let Ok(mut queue) = self.bridge.bakes.lock() {
                queue.push(request);
            }
            self.bridge.request_redraw();
        }
        if self.cached_document_revision != Some(self.session.native_visual_revision()) {
            self.refresh_scene();
        }
        if let Some(panel) = self.session.native_take_panel_focus() {
            if panel == "material_program_new" {
                materials::new_program(self, false, window, cx);
            }
            if panel == "program_editor"
                && let Some(id) = self.session.native_current_program()
            {
                self.materials.program = Some(id.clone());
                materials::edit_program(self, &id, window, cx);
            }
            if panel == "script_new" || panel == "script_edit" {
                scripts::edit(self, panel == "script_new", window, cx);
            }
            if panel == "tree_new" || panel == "tree_edit" {
                materials::edit_tree(self, panel == "tree_new", panel == "tree_edit", window, cx);
            }
            if let Some(id) = match panel.as_str() {
                "material_editor_foliage" => Some(meshcraft_core::document::procedural::FOLIAGE),
                "material_editor_water" => Some(meshcraft_core::document::procedural::WATER),
                "material_editor_brick" => Some(meshcraft_core::document::procedural::BRICK),
                "material_editor_wood" => Some(meshcraft_core::document::procedural::WOOD),
                _ => None,
            } {
                let mut material = self.cached_document.next_material();
                meshcraft_core::document::procedural::apply_preset(&mut material, id);
                materials::edit(self, material, window, cx);
            }
            if panel == "material_editor_grass" {
                let mut material = self.cached_document.next_material();
                material.name = "Grass".into();
                material.color = Rgba8::new(65, 130, 35, 255);
                material.procedural =
                    Some(meshcraft_core::document::procedural::ProceduralMaterial::default());
                materials::edit(self, material, window, cx);
            } else if panel == "material_editor_new" {
                materials::edit(self, self.cached_document.next_material(), window, cx);
            } else if panel == "material_editor" {
                if let Some(id) = self.session.native_current_material() {
                    self.materials.selected = Some(id);
                }
                let material = materials::selected_material(
                    &self.cached_document,
                    self.materials.selected.as_deref(),
                );
                materials::edit(self, material, window, cx);
            } else if panel == "material_library" {
                self.materials.tab = materials::Tab::Library;
                if let Some((index, title)) = layout::panel_location("materials") {
                    self.open_settings_panel = Some(title);
                    self.collapsed_settings_panels.remove(title);
                    self.settings_scroll.scroll_to_top_of_item(index);
                }
            } else if let Some((index, title)) = layout::panel_location(&panel) {
                self.open_settings_panel = Some(title);
                self.collapsed_settings_panels.remove(title);
                self.settings_scroll.scroll_to_top_of_item(index);
            }
        }
        home::prepare(self, window);
        thumbnails::prepare(self, window, cx);
        material_thumbnails::prepare(self, window);
        architecture::prepare(self, window, cx);
        settings::prepare(self, window, cx);
        parameters::prepare(self, window, cx);
        annotations::prepare(self, window, cx);
        automation::prepare(self, window, cx);
        self.prepare_palette(window, cx);

        let menu_bar = div()
            .h(px(layout::MENU_HEIGHT))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .bg(rgb(0x171b22))
            .children(
                MENU_NAMES
                    .iter()
                    .copied()
                    .filter(|menu| {
                        preferences
                            .menu_visibility
                            .get(*menu)
                            .copied()
                            .unwrap_or(true)
                    })
                    .map(|menu| {
                        let active = self.open_menu == Some(menu);
                        let button = Button::new(SharedString::from(format!("menu/{menu}")))
                            .label(menu)
                            .xsmall()
                            .ghost()
                            .selected(active)
                            .h(px(24.))
                            .px(px(6.))
                            .font_weight(gpui::FontWeight::NORMAL)
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle_menu(menu);
                                    cx.notify();
                                }),
                            );
                        let bounds_store = Arc::clone(&self.menu_bounds);
                        div().relative().child(button).child(
                            canvas(
                                move |bounds, _, _| {
                                    if let Ok(mut menu_bounds) = bounds_store.lock() {
                                        menu_bounds.insert(menu, bounds);
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                    }),
            );

        let ribbon_tabs = div()
            .h(px(layout::TAB_HEIGHT))
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .bg(rgb(0x222a34))
            .children(RIBBON_TABS.iter().copied().map(|tab| {
                let active = self.active_ribbon_tab == tab;
                let button = Button::new(SharedString::from(format!("ribbon-tab/{tab}")))
                    .label(tab)
                    .small()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.active_ribbon_tab = tab;
                            this.open_menu = None;
                            cx.notify();
                        }),
                    );
                let button = if active {
                    button.primary()
                } else {
                    button.ghost()
                };
                div()
                    .relative()
                    .child(button)
                    .child(workspace_controls::bounds_probe(
                        self,
                        format!("ribbon/{tab}"),
                    ))
            }));

        let (ribbon, left_panel, right_panel) = {
            let tab = self.active_ribbon_tab;
            let mut bindings = layout::LayoutBindings::new(self, cx);
            (
                layout::ribbon_content(tab, &mut bindings),
                layout::left_toolbars(&mut bindings),
                layout::right_settings_panel(&mut bindings),
            )
        };

        let viewport_bridge_down_left =
            cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                let (x, y) = this.viewport_point(event.position, window);
                window.focus(&this.focus);
                this.pointer_down(event.button, x, y, event.modifiers);
                cx.notify();
            });
        let viewport_bridge_move = cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
            if this.workspace_controls.resizing {
                workspace_controls::resize_move(this, event, window, cx);
                cx.stop_propagation();
                return;
            }
            let (x, y) = this.viewport_point(event.position, window);
            this.pointer_move(x, y, event.modifiers, event.pressed_button);
            cx.notify();
        });
        let viewport_bridge_up_left =
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                if this.workspace_controls.resizing {
                    workspace_controls::finish_resize(this, cx);
                    cx.stop_propagation();
                    return;
                }
                let (x, y) = this.viewport_point(event.position, window);
                this.pointer_up(event.button, x, y);
                cx.notify();
            });
        let viewport_bridge_scroll =
            cx.listener(|this, event: &gpui::ScrollWheelEvent, window, cx| {
                let (x, y) = this.viewport_point(event.position, window);
                if !this.viewport_input_blocked() && this.cursor_in_viewport(x, y) {
                    // Some platforms send Shift-wheel as horizontal scrolling.
                    let axis = |x: f32, y: f32| if event.modifiers.shift { x + y } else { y };
                    let steps = match event.delta {
                        gpui::ScrollDelta::Pixels(delta) => {
                            axis(f32::from(delta.x), f32::from(delta.y)) / 80.0
                        }
                        gpui::ScrollDelta::Lines(delta) => axis(delta.x, delta.y),
                    };
                    this.wheel_camera(steps, event.modifiers);
                    cx.notify();
                }
            });
        let viewport = div()
            .id("meshcraft-viewport")
            .relative()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .overflow_hidden()
            .bg(rgb(0xe0ecf7))
            .child(self.viewport_canvas.clone())
            .on_mouse_down(gpui::MouseButton::Left, viewport_bridge_down_left)
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    let (x, y) = this.viewport_point(event.position, window);
                    window.focus(&this.focus);
                    this.pointer_down(event.button, x, y, event.modifiers);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Middle,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    let (x, y) = this.viewport_point(event.position, window);
                    window.focus(&this.focus);
                    this.pointer_down(event.button, x, y, event.modifiers);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Middle,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    let (x, y) = this.viewport_point(event.position, window);
                    this.pointer_up(event.button, x, y);
                    cx.notify();
                }),
            )
            .on_mouse_move(viewport_bridge_move)
            .on_mouse_up(gpui::MouseButton::Left, viewport_bridge_up_left)
            .on_mouse_up(
                gpui::MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    let (x, y) = this.viewport_point(event.position, window);
                    this.pointer_up(event.button, x, y);
                    cx.notify();
                }),
            )
            .on_scroll_wheel(viewport_bridge_scroll)
            .child(
                div()
                    .absolute()
                    .top(px(10.))
                    .left(px(12.))
                    .px(px(9.))
                    .py(px(5.))
                    .rounded(px(3.))
                    .bg(rgb(0xf4f7fa))
                    .text_sm()
                    .text_color(rgb(0x27394b))
                    .child(format!(
                        "{} · {} · middle-drag / Shift+right-drag pan · wheel {}{}{}",
                        self.session.active_tool_label(),
                        if self.walking {
                            "Walkthrough: WASD move · Q/E height · Space jump · right-drag look"
                        } else if self.camera.orthographic {
                            "Orthographic · right-drag orbit"
                        } else {
                            "Perspective · right-drag orbit"
                        },
                        if self.walking { "move" } else { "zoom" },
                        if self.session.native_point_input_hint().is_empty() {
                            ""
                        } else {
                            " · "
                        },
                        self.session.native_point_input_hint()
                    )),
            );

        let viewport = viewport.children(annotations::labels(self));
        let viewport = viewport.when(!self.scripts.errors.is_empty(), |view| {
            view.child(
                div()
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .p(px(8.))
                    .bg(rgb(0x42292b))
                    .text_color(rgb(0xffc3b8))
                    .child(self.scripts.errors.join("\n")),
            )
        });
        let viewport = viewport.when(
            self.session.native_edit_context() != EditContext::Document,
            |viewport| {
                viewport.child(
                    div()
                        .absolute()
                        .top(px(10.))
                        .right(px(12.))
                        .occlude()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new("viewport/selection.exit_context")
                                .label("Finish Editing")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dispatch("selection.exit_context");
                                    cx.notify();
                                })),
                        ),
                )
            },
        );

        let viewport = viewport.when_some(self.feedback.as_ref(), |viewport, feedback| {
            viewport.child(
                div()
                    .absolute()
                    .top(px(47.))
                    .left(px(12.))
                    .right(px(12.))
                    .child(
                        div()
                            .px(px(9.))
                            .py(px(5.))
                            .rounded(px(3.))
                            .bg(rgb(0xf4f7fa))
                            .text_sm()
                            .text_color(rgb(0x27394b))
                            .child(feedback.text.clone()),
                    ),
            )
        });

        let body = div()
            .flex()
            .flex_1()
            .min_h(px(0.))
            .when(preferences.left_panel_visible, |body| {
                body.child(left_panel)
            })
            .child(viewport)
            .child(right_panel);
        let status_text = self.session.status_text().to_owned();
        let status_tooltip = status_text.clone();
        let status = div()
            .h(px(layout::STATUS_HEIGHT))
            .min_h(px(layout::STATUS_HEIGHT))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(9.))
            .bg(rgb(0x171b22))
            .text_xs()
            .text_color(rgb(0xb7c3d0))
            .child(
                div()
                    .id("status-message")
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .child(status_text)
                    .tooltip(move |window, cx| {
                        let details = status_tooltip.clone();
                        gpui_component::tooltip::Tooltip::element(move |_, _| {
                            div()
                                .w(px(680.))
                                .whitespace_normal()
                                .text_sm()
                                .text_color(rgb(0xd8e2ef))
                                .child(details.clone())
                        })
                        .max_w(px(720.))
                        .whitespace_normal()
                        .build(window, cx)
                    }),
            )
            .child(self.resource_hud.clone());

        if self.open_menu != Some(title_tools::RECENT_MENU) {
            self.files = files::Ui::default();
        }
        let popup = self.open_menu.and_then(|menu| {
            let bounds = self.menu_bounds.lock().ok()?.get(menu).copied()?;
            if menu == title_tools::RECENT_MENU {
                return Some(files::recent_popup(self, bounds, window, cx));
            }
            let catalog = MeshcraftApp::command_catalog();
            let entries = crate::functional_ui::sections(menu)
                .flat_map(|s| s.commands.iter())
                .filter_map(|(id, label)| {
                    catalog
                        .iter()
                        .find(|c| c.id.as_str() == *id)
                        .cloned()
                        .map(|command| ((*label).to_owned(), Some(command)))
                })
                .collect::<Vec<_>>();
            Some(
                div()
                    .id("menu-popup")
                    .absolute()
                    .top(bounds.origin.y + bounds.size.height + px(3.))
                    .left(bounds.origin.x)
                    .w(px(290.))
                    .max_h(px(680.))
                    .p(px(5.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .border_1()
                    .border_color(rgb(0x536477))
                    .bg(rgb(0x202832))
                    .shadow_lg()
                    .occlude()
                    .overflow_y_scroll()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.open_menu = None;
                        cx.notify();
                    }))
                    .children(
                        entries
                            .into_iter()
                            .scan(String::new(), |previous, (label, command)| {
                                let section = command
                                    .as_ref()
                                    .and_then(|c| c.presentation.menu_path.get(1))
                                    .cloned()
                                    .unwrap_or_default();
                                let heading = (section != *previous).then_some(section.clone());
                                *previous = section;
                                Some((label, command, heading))
                            })
                            .map(|(label, command, heading)| {
                                let button =
                                    Button::new(SharedString::from(format!("menu/{menu}/{label}")))
                                        .child(labeled_command(
                                            label,
                                            command.as_ref().and_then(command_icon),
                                            256.,
                                        ))
                                        .small()
                                        .text();
                                let item = if let Some(command) = command {
                                    let id = command.id.as_str().to_owned();
                                    button
                                        .disabled(!command_enabled(&self.session, &command))
                                        .on_mouse_down(
                                            gpui::MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.open_menu = None;
                                                this.dispatch_with_clipboard(&id, cx);
                                                cx.notify();
                                            }),
                                        )
                                } else {
                                    button.disabled(true)
                                };
                                div()
                                    .flex()
                                    .flex_col()
                                    .when_some(heading, |row, title| {
                                        row.child(
                                            div()
                                                .px(px(6.))
                                                .pt(px(7.))
                                                .text_xs()
                                                .text_color(rgb(0x9db0c4))
                                                .child(title),
                                        )
                                    })
                                    .child(item)
                                    .into_any_element()
                            }),
                    )
                    .into_any_element(),
            )
        });

        let command_palette = self.command_palette_open.then(|| {
            let commands = self.palette_commands();
            let width = (f32::from(window.viewport_size().width) - 32.).clamp(220., 580.);
            let cluster = self
                .workspace_controls
                .bounds
                .lock()
                .ok()
                .and_then(|bounds| bounds.get("search/cluster").copied());
            let left = cluster
                .map_or(f32::from(window.viewport_size().width) - width, |bounds| {
                    f32::from(bounds.origin.x + bounds.size.width) - width
                })
                .max(8.);
            let list_height = (f32::from(window.viewport_size().height) - 240.).clamp(100., 390.);
            div()
                .id("command-palette")
                .occlude()
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(
                    move |this, event: &gpui::MouseDownEvent, window, cx| {
                        // The box and its buttons belong to the list.
                        if cluster.is_some_and(|bounds| bounds.contains(&event.position)) {
                            return;
                        }
                        this.command_palette_open = false;
                        window.focus(&this.focus);
                        cx.notify();
                    },
                ))
                .absolute()
                .top(px(layout::TITLE_BAR_HEIGHT + 2.))
                .left(px(left))
                .w(px(width))
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .border_1()
                .border_color(rgb(0x60768a))
                .bg(rgb(0x1e2630))
                .shadow_lg()
                .child(
                    div()
                        .text_sm()
                        .child(format!("Commands · {} matches", commands.len())),
                )
                .child(workspace_controls::bounds_probe(
                    self,
                    "search/list".to_owned(),
                ))
                .child(
                    div()
                        .id("command-palette-results")
                        .track_scroll(&self.palette_scroll)
                        .max_h(px(list_height))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .when(commands.is_empty(), |list| {
                            list.child(
                                div()
                                    .p(px(10.))
                                    .text_sm()
                                    .text_color(rgb(0xa4b2c1))
                                    .child("No matching commands"),
                            )
                        })
                        .children(commands.into_iter().enumerate().map(|(index, command)| {
                            let id = command.id.as_str().to_owned();
                            Button::new(command_button_id("palette", &command))
                                .child(labeled_command(
                                    palette_label(&command),
                                    command_icon(&command),
                                    width - 52.,
                                ))
                                .small()
                                .text()
                                .w_full()
                                .when(index == self.palette_selected, |button| {
                                    button.bg(rgb(0x35516a))
                                })
                                .when(!command_enabled(&self.session, &command), |button| {
                                    button.text_color(rgb(0x8c98a5))
                                })
                                .tooltip(id)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.palette_selected = index;
                                    this.execute_palette_command(&command, window, cx);
                                    cx.notify();
                                }))
                        })),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xa4b2c1))
                        .child("↑/↓: select · Enter: execute selected · Escape: close"),
                )
                .into_any_element()
        });

        let close_view = cx.entity().downgrade();
        let home_open = self.session.native_home_open();
        let home_view = home_open.then(|| home::render(self, cx));
        let title_tools = (!home_open).then(|| title_tools::render(self, cx));
        let title_blocked = title_tools::blocked(self);
        let title_search = title_tools::search(self, window, cx);
        let title_bar = gpui_component::TitleBar::new()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(gpui::img("branding/meshcraft.png").size(px(24.)))
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        Button::new("home/toggle")
                            .icon(gpui_component::Icon::default().path("icons/home.svg"))
                            .xsmall()
                            .ghost()
                            .selected(home_open)
                            .disabled(title_blocked)
                            .tooltip("Home")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dispatch("file.home");
                                cx.notify();
                            })),
                    )
                    .children(title_tools)
                    // The vendored bar will not shrink below its content, so the title is
                    // positioned out of flow: a long path must not push out the window controls.
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(20.))
                            .child(
                                div().absolute().inset_0().flex().items_center().child(
                                    div()
                                        .w_full()
                                        .text_sm()
                                        .truncate()
                                        .child(self.window_title.clone()),
                                ),
                            )
                            .child(workspace_controls::bounds_probe(
                                self,
                                "window/title".to_owned(),
                            )),
                    )
                    .child(title_search),
            )
            // Right-aligned, immediately before the minimise/restore/close controls.
            .child(coffee::button(self, window, cx))
            .on_close_window(move |_, _, cx| {
                let _ = close_view.update(cx, |shell, cx| {
                    shell.dispatch("app.quit");
                    cx.notify();
                });
            });
        let mut root = div()
            .id("meshcraft-shell")
            .when(home_open, |root| root.key_context(home::KEY_CONTEXT))
            .on_action(cx.listener(|this, _: &home::NextItem, _, cx| {
                home::move_selection(this, false);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &home::PreviousItem, _, cx| {
                home::move_selection(this, true);
                cx.notify();
            }))
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(0x1b2027))
            .text_color(rgb(0xe3e8ee))
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if workspace_controls::capture_key(this, event, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if (event.keystroke.modifiers.control || event.keystroke.modifiers.platform)
                    && event.keystroke.key == "v"
                {
                    this.sync_clipboard(cx);
                }
                if this.palette_key(&event.keystroke.key, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if scripts::capture_key(this, event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.scripts.editor.is_some() {
                    if event.keystroke.key == "escape" {
                        scripts::close(this, window, cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                if this.ifc.editor.is_some() {
                    if event.keystroke.key == "escape" {
                        this.ifc.editor = None;
                        window.focus(&this.focus);
                        cx.stop_propagation();
                    }
                    return;
                }
                if materials::capture_key(this, event, window, cx) {
                    return;
                }
                if this.materials.editor.is_some() {
                    if event.keystroke.key == "escape" {
                        materials::close(this, window, cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                if this.session.native_coffee_open() {
                    if event.keystroke.key == "escape" {
                        this.session.native_set_coffee_open(false);
                        window.focus(&this.focus);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if this.command_palette_open {
                    if event.keystroke.key == "escape"
                        || (event.keystroke.key == "p"
                            && event.keystroke.modifiers.control
                            && event.keystroke.modifiers.shift)
                    {
                        this.command_palette_open = false;
                        this.palette_clear_pending = true;
                        window.focus(&this.focus);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    return;
                }
                if this.session.native_prototype_deletion_prompt().is_some() {
                    if event.keystroke.key == "escape" {
                        this.session.native_resolve_prototype_deletion(false);
                        this.refresh_scene();
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if this.session.native_document_replacement_prompt().is_some() {
                    if event.keystroke.key == "escape" {
                        this.session.native_resolve_document_replacement(
                            crate::app::ReplacementDecision::Cancel,
                        );
                        this.refresh_scene();
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if this.open_menu.is_some() && event.keystroke.key == "escape" {
                    this.open_menu = None;
                    window.focus(&this.focus);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if this.session.native_home_open() && home::key_down(this, event, cx) {
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if this.settings.active.is_some() {
                    if event.keystroke.key == "escape" {
                        this.settings.active = None;
                        window.focus(&this.focus);
                    }
                    return;
                }
                if !this.focus.is_focused(window) {
                    return;
                }
                this.shortcut(event);
                cx.notify();
            }))
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                    workspace_controls::resize_move(this, event, window, cx);
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    workspace_controls::finish_resize(this, cx);
                }),
            )
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, _| {
                if let Some(index) = walk_key(&event.keystroke.key) {
                    this.walk_keys[index] = false;
                }
            }))
            .child(title_bar)
            .when(preferences.menu_bar_visible, |root| root.child(menu_bar))
            .when(preferences.ribbon_visible && !home_open, |root| {
                root.child(ribbon_tabs).child(ribbon)
            })
            .when(!home_open, |root| root.child(body))
            .children(home_view)
            .child(status);
        if let Some(popup) = popup {
            root = root.child(popup);
        }
        if let Some(command_palette) = command_palette {
            root = root.child(command_palette);
        }
        if let Some(coffee_popup) = coffee::overlay(self, cx) {
            root = root.child(coffee_popup);
        }
        if let Some(editor) = scripts::overlay(self, cx) {
            root = root.child(editor);
        }
        if let Some(ifc_editor) = ifc::overlay(self, cx) {
            root = root.child(ifc_editor);
        }
        if let Some(material_editor) = materials::overlay(self, cx) {
            root = root.child(material_editor);
        }
        root = root.children(files::replacement_dialog(self, cx));
        root = root.children(files::prototype_deletion_dialog(self, cx));
        root
    }
}

pub fn run_native(
    window_size: [f32; 2],
    maximized: bool,
    session: MeshcraftApp,
    mcp_port: Option<u16>,
) -> Result<(), String> {
    let startup_error = Arc::new(Mutex::new(None));
    let window_error = startup_error.clone();
    // GPUI currently unwraps backend initialization errors. Catch only this
    // constructor, before renderer threads start; runtime/editor panics still propagate.
    let application = std::panic::catch_unwind(Application::new).map_err(|payload| {
        let detail = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("graphics backend initialization panicked");
        format!("Could not initialize Meshcraft graphics: {detail}")
    })?;
    let mut renderer = RaylibWorker::start();
    let bridge = renderer.bridge.clone();
    let shutdown = renderer.shutdown.clone();
    application
        .with_assets(crate::assets::ComponentAssets)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            home::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            // Strong, consistent button/list hover contrast on the dark shell (#28).
            {
                let theme = cx.global_mut::<Theme>();
                theme.colors.secondary = rgb(0x31465b).into();
                theme.colors.secondary_hover = rgb(0x4b6682).into();
                theme.colors.secondary_active = rgb(0x58799a).into();
                theme.colors.list_hover = rgb(0x405975).into();
            }
            let requested_size = size(px(window_size[0]), px(window_size[1]));
            let centered = WindowBounds::centered(requested_size, cx);
            let bounds = if maximized {
                match centered {
                    WindowBounds::Windowed(bounds) => WindowBounds::Maximized(bounds),
                    other => other,
                }
            } else {
                centered
            };
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    window_min_size: Some(size(px(coffee::MIN_WINDOW_WIDTH), px(540.))),
                    app_id: Some("meshcraft".into()),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some(application_title(None).into()),
                        ..gpui_component::TitleBar::title_bar_options()
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    window.on_window_should_close(cx, move |_, cx| {
                        shutdown.stop_and_wait();
                        cx.quit();
                        true
                    });
                    let bridge_for_view = bridge.clone();
                    let shell = cx.new(|view_cx| {
                        let bridge_for_observer = bridge_for_view.clone();
                        publish_layout(&bridge_for_view, window, &session.native_ui_preferences());
                        view_cx
                        .observe_window_bounds(
                            window,
                            move |view: &mut MeshcraftShell,
                                  window: &mut Window,
                                  cx: &mut Context<MeshcraftShell>| {
                                view.layout = publish_layout(&bridge_for_observer, window, &view.session.native_ui_preferences());
                                cx.notify();
                            },
                        )
                        .detach();
                        let mut shell = MeshcraftShell::new(bridge_for_view, session, view_cx);
                        if let Some(port) = mcp_port {
                            automation::start_on_launch(&mut shell, port, view_cx);
                        }
                        window.focus(&shell.focus);
                        shell
                    });
                    cx.new(|cx| gpui_component::Root::new(shell, window, cx))
                },
            );
            if let Err(error) = opened {
                let message = format!("Could not initialize Meshcraft graphics: {error:#}");
                *window_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(message);
                // Linux starts calloop after this launch callback and resets its
                // stop signal. Queue shutdown inside the running event loop.
                cx.spawn(async |cx| {
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
                return;
            }
            cx.activate(true);
        });
    renderer.stop();
    let error = startup_error
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    match error {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

// Scale the logarithmic zoom rate; Alt takes precedence when both modifiers are held.
fn wheel_zoom_steps(steps: f32, modifiers: gpui::Modifiers) -> f32 {
    steps
        * if modifiers.alt {
            0.05
        } else if modifiers.control {
            0.1
        } else {
            1.0
        }
}

#[cfg(test)]
mod tests {

    #[test]
    fn construction_cursor_keeps_its_screen_size_at_any_model_scale() {
        use super::*;
        let size = (1270.0, 895.0);
        for distance in [1.5_f32, 15.0, 150.0, 1500.0] {
            for orthographic in [false, true] {
                let camera = OrbitCamera {
                    distance,
                    orthographic,
                    ..OrbitCamera::default()
                };
                let point = camera.target;
                let right = (camera.target - camera.position())
                    .cross(camera.up)
                    .try_normalized(1.0e-12)
                    .unwrap();
                let pixel = world_per_pixel(camera, size.1, point);
                let tip = point + right * (CURSOR_AXIS_PIXELS * pixel);
                let (a, _) = project_point(camera, size, point).unwrap();
                let (b, _) = project_point(camera, size, tip).unwrap();
                let drawn = f64::from((b - a).abs());
                assert!(
                    (drawn - CURSOR_AXIS_PIXELS).abs() < 0.5,
                    "distance {distance}: drew {drawn} px"
                );
            }
        }
    }

    #[test]
    #[ignore = "manual selection latency probe; set MESHCRAFT_BENCH_PROJECT"]
    fn selection_activation_latency_probe() {
        use super::*;
        let path =
            std::env::var("MESHCRAFT_BENCH_PROJECT").expect("MESHCRAFT_BENCH_PROJECT required");
        let document = meshcraft_io::project::read_project(&std::fs::read(path).unwrap())
            .unwrap()
            .document;
        let mut camera = OrbitCamera::default();
        camera.fit(&document);
        let start = Instant::now();
        let targets = selection_region_in_context(
            &document,
            camera,
            (850., 781.),
            (0., 0.),
            (850., 781.),
            false,
            &EditContext::Document,
        );
        eprintln!(
            "Marquee projection: {:?}, candidates {}",
            start.elapsed(),
            targets.len()
        );
        let mut app = MeshcraftApp::new_native_session(document, String::new(), None);
        let start = Instant::now();
        app.apply_native_selection_region(targets, false, SelectionMode::Replace);
        eprintln!(
            "Normalize/filter/apply: {:?}, selected {}",
            start.elapsed(),
            app.native_selection_summary().total()
        );
        let start = Instant::now();
        let view = app.native_view_snapshot();
        eprintln!("View snapshot {:?}", start.elapsed());
        let start = Instant::now();
        std::hint::black_box(layout::SceneCounts::from_document(&view));
        eprintln!("Scene counts {:?}", start.elapsed());
        let start = Instant::now();
        let counts = app.native_selection_mesh_counts(&view);
        eprintln!("Selection mesh {:?}: {:?}", counts, start.elapsed());
        let start = Instant::now();
        std::hint::black_box(app.native_selected_architectures());
        std::hint::black_box(app.native_architecture_payload());
        eprintln!("Architecture properties {:?}", start.elapsed());
        let start = Instant::now();
        std::hint::black_box(app.native_script_parameters());
        eprintln!("Script parameters {:?}", start.elapsed());
        let all = Instant::now();
        for c in MeshcraftApp::command_catalog() {
            let start = Instant::now();
            std::hint::black_box(app.query_command_state(c.id.as_str()));
            if start.elapsed().as_micros() > 500 {
                eprintln!("Command {} {:?}", c.id.as_str(), start.elapsed());
            }
        }
        eprintln!("All command queries {:?}", all.elapsed());
    }
    #[test]
    fn unchanged_selected_scene_does_not_schedule_another_gpu_frame() {
        use super::*;
        let bridge = ViewportBridge::new();
        let mut scene = RenderScene::default();
        scene.selection.push(SelectionTarget {
            occurrence: meshcraft_core::document::OccurrenceRef::scene_root(),
            entity: SelectedEntity::Occurrence,
        });
        bridge.publish_scene(scene.clone());
        let revision = *bridge.redraw.0.lock().unwrap();
        for _ in 0..30 {
            bridge.publish_scene(scene.clone());
        }
        assert_eq!(*bridge.redraw.0.lock().unwrap(), revision);
        scene.selection.clear();
        bridge.publish_scene(scene.clone());
        assert_eq!(*bridge.redraw.0.lock().unwrap(), revision + 1);
        assert!(scene.black_model_lines);
        scene.black_model_lines = false;
        bridge.publish_scene(scene.clone());
        assert_eq!(*bridge.redraw.0.lock().unwrap(), revision + 2);
        bridge.publish_scene(scene);
        assert_eq!(*bridge.redraw.0.lock().unwrap(), revision + 2);
    }
    use super::layout::ribbon_groups;
    use super::{
        OrbitCamera, ViewportBridge, ViewportLayout, ribbon_command_for_key, viewport_physical_rect,
    };
    use super::{
        application_title, palette_commands, palette_label, palette_matches, palette_next,
        replace_presented_image,
    };
    use crate::MeshcraftApp;
    use gpui::RenderImage;
    use image::{Frame, ImageBuffer};
    use std::sync::Arc;

    #[test]
    fn architectural_marquee_uses_effective_geometry_instead_of_rebuilding_parameters() {
        use super::*;
        use meshcraft_core::document::{
            DefinitionKind, InstanceEdits,
            architecture::{Element, Frame},
        };
        let mut d = Document::new();
        let def = d.add_definition("Frame", DefinitionKind::Architecture);
        d.put_architecture(
            def,
            None,
            Element::Frame(Frame {
                contour: vec![
                    Vec3::new(-2., 0., 0.),
                    Vec3::new(2., 0., 0.),
                    Vec3::new(2., 2., 0.),
                    Vec3::new(-2., 2., 0.),
                ],
                ..Default::default()
            }),
        )
        .unwrap();
        let occurrence = meshcraft_core::operations::objects::place_definition(
            &mut d,
            &EditContext::Document,
            def,
            Vec3::ZERO,
            None,
            false,
        )
        .unwrap();
        let mut geometry = d.effective_geometry(&occurrence).unwrap().clone();
        for vertex in geometry.vertices.values_mut() {
            vertex.position.x += 6.;
        }
        d.set_occurrence_edits(
            occurrence,
            InstanceEdits {
                geometry_replacement: Some(geometry),
                ..Default::default()
            },
        );
        let camera = OrbitCamera {
            eye: Some(Vec3::new(4., 1., 14.)),
            target: Vec3::new(4., 1., 0.),
            ..Default::default()
        };
        let hits = selection_region_in_context(
            &d,
            camera,
            (800., 600.),
            (380., 100.),
            (700., 500.),
            false,
            &EditContext::Document,
        );
        assert_eq!(
            1,
            hits.len(),
            "window contains the effective frame, not its original parameter mesh"
        );
    }
    #[test]
    fn architectural_window_selection_requires_the_whole_realized_owner() {
        use super::*;
        use meshcraft_core::document::architecture::{Element, Frame};
        let mut d = Document::new();
        let def = d.ensure_scene_root();
        d.put_architecture(
            def,
            None,
            Element::Frame(Frame {
                contour: vec![
                    Vec3::new(-2., 0., 0.),
                    Vec3::new(2., 0., 0.),
                    Vec3::new(2., 2., 0.),
                    Vec3::new(-2., 2., 0.),
                ],
                ..Default::default()
            }),
        )
        .unwrap();
        let camera = OrbitCamera {
            eye: Some(Vec3::new(0., 1., 14.)),
            target: Vec3::new(0., 1., 0.),
            ..Default::default()
        };
        let region = |crossing| {
            selection_region_in_context(
                &d,
                camera,
                (800., 600.),
                (0., 0.),
                (400., 600.),
                crossing,
                &EditContext::Document,
            )
        };
        assert!(
            region(false).is_empty(),
            "a contained edge cannot select a partly contained owner"
        );
        assert_eq!(
            1,
            region(true).len(),
            "crossing a facet selects its owner once"
        );
        let all = selection_region_in_context(
            &d,
            camera,
            (800., 600.),
            (0., 0.),
            (800., 600.),
            false,
            &EditContext::Document,
        );
        assert_eq!(1, all.len());
    }
    #[test]
    fn frame_picking_and_both_marquee_directions_share_canonical_entity_targets() {
        use super::*;
        use meshcraft_core::document::{
            DefinitionKind,
            architecture::{Element, Frame, FrameKind},
        };
        use meshcraft_core::selection::SelectionKind;
        for legacy in [false, true] {
            let mut d = Document::new();
            for (x, kind) in [(-3., FrameKind::Window), (1., FrameKind::Door)] {
                let contour = vec![
                    Vec3::new(x, 0., 0.),
                    Vec3::new(x + 2., 0., 0.),
                    Vec3::new(x + 2., 2., 0.),
                    Vec3::new(x, 2., 0.),
                ];
                let owner = if legacy {
                    d.add_definition("Legacy Frame", DefinitionKind::Architecture)
                } else {
                    Document::SCENE_ROOT_DEFINITION_ID
                };
                d.put_architecture(
                    owner,
                    None,
                    Element::Frame(Frame {
                        kind,
                        contour,
                        glazing_enabled: kind == FrameKind::Window,
                        ..Default::default()
                    }),
                )
                .unwrap();
                if legacy {
                    meshcraft_core::operations::objects::place_definition(
                        &mut d,
                        &EditContext::Document,
                        owner,
                        Vec3::ZERO,
                        None,
                        false,
                    )
                    .unwrap();
                }
            }
            let camera = OrbitCamera {
                eye: Some(Vec3::new(0., 1., 14.)),
                target: Vec3::new(0., 1., 0.),
                yaw: 0.,
                pitch: 0.,
                ..Default::default()
            };
            let mut app = MeshcraftApp::new_native_session(d, "Ready".into(), None);
            let expected = app
                .document_snapshot()
                .architecture_elements()
                .into_iter()
                .map(|e| e.target)
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(2, expected.len());
            for (x, _) in [(-3., FrameKind::Window), (1., FrameKind::Door)] {
                let hit = app
                    .pick_native_target(Vec3::new(x + 0.03, 1., 10.), -Vec3::Z, 0.01)
                    .unwrap();
                assert!(expected.contains(&hit));
            }
            for crossing in [false, true] {
                let (start, end) = if crossing {
                    ((799., 599.), (1., 1.))
                } else {
                    ((1., 1.), (799., 599.))
                };
                let hits = selection_region_in_context(
                    &app.document_snapshot(),
                    camera,
                    (800., 600.),
                    start,
                    end,
                    crossing,
                    &EditContext::Document,
                );
                app.apply_native_selection_region(hits, crossing, SelectionMode::Replace);
                let selected = app
                    .native_selection_targets()
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>();
                assert_eq!(expected, selected);
                assert_eq!(0, app.native_selection_summary().objects);
                assert_eq!(
                    2,
                    app.native_selection_summary().count(SelectionKind::Frame)
                );
                let result =
                    app.dispatch_command("edit.copy_selection", &CommandPayload::default());
                assert_eq!(CommandCompletion::Completed, result.result.completion);
                let result =
                    app.dispatch_command("edit.paste_in_place", &CommandPayload::default());
                assert_eq!(CommandCompletion::Completed, result.result.completion);
                assert_eq!(4, app.document_snapshot().architecture_elements().len());
                app.dispatch_command("edit.undo", &CommandPayload::default());
            }
        }
    }

    #[test]
    fn wheel_modifiers_reduce_the_zoom_rate() {
        let plain = gpui::Modifiers::default();
        let ctrl = gpui::Modifiers {
            control: true,
            ..plain
        };
        let alt = gpui::Modifiers { alt: true, ..plain };
        let both = gpui::Modifiers {
            control: true,
            alt: true,
            ..plain
        };
        for steps in [-3., 1., 4.] {
            assert_eq!(super::wheel_zoom_steps(steps, plain), steps);
            assert_eq!(super::wheel_zoom_steps(steps, ctrl), steps * 0.1);
            assert_eq!(super::wheel_zoom_steps(steps, alt), steps * 0.05);
            assert_eq!(super::wheel_zoom_steps(steps, both), steps * 0.05);
        }
    }
    #[test]
    fn viewport_bounds_follow_visibility_at_each_dpi() {
        for scale in [1.0, 1.5, 2.0] {
            for (menu, ribbon, header) in [
                (true, true, 159.),
                (true, false, 34.),
                (false, true, 125.),
                (false, false, 0.),
            ] {
                for (left, margin) in [(true, 230.), (false, 0.)] {
                    let bounds =
                        viewport_physical_rect(1882., 1043., scale, menu, ribbon, left, 230.);
                    assert_eq!(bounds.x, (margin * scale) as i32);
                    assert_eq!(bounds.y, ((header + 34.) * scale).round() as i32);
                    assert_eq!(
                        bounds.width,
                        ((1882. - margin - 420.) * scale).round() as u32
                    );
                    assert_eq!(
                        bounds.height,
                        ((1043. - header - 34. - 26.) * scale).round() as u32
                    );
                }
            }
        }
    }

    #[test]
    fn resizing_left_panel_changes_only_the_viewport_origin_and_width_at_each_dpi() {
        for scale in [1., 1.5, 2.] {
            let small = viewport_physical_rect(1920., 1080., scale, true, true, true, 200.);
            let large = viewport_physical_rect(1920., 1080., scale, true, true, true, 380.);
            assert_eq!(large.x - small.x, (180. * scale) as i32);
            assert_eq!(small.width - large.width, (180. * scale) as u32);
            assert_eq!(small.height, large.height);
            assert_eq!(small.y, large.y);
        }
    }
    #[test]
    fn ribbon_tabs_hold_the_requested_groups_in_order() {
        use crate::functional_ui as ui;
        let titles = |tab| {
            ribbon_groups(tab)
                .iter()
                .map(|section| section.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ui::RIBBON_TABS,
            [
                "Home",
                "Construction",
                "Solids",
                "Civil",
                "Materials",
                "Objects & Hotspots",
                "Settings",
            ]
        );
        assert_eq!(
            titles("Home"),
            ["Selection", "Draw", "Annotations", "Transform", "Guides"]
        );
        assert_eq!(
            titles("Construction"),
            ["Construct", "Advanced", "Modify", "Arrays"]
        );
        assert_eq!(
            titles("Objects & Hotspots"),
            [
                "Prototypes, Instances & Groups",
                "Scripts & GPU",
                "External Prototypes",
                "Hotspots",
            ]
        );
        assert_eq!(titles("Settings")[0], "Input & Settings");
    }

    #[test]
    fn every_placed_command_stays_on_the_ribbon_or_title_bar() {
        use crate::functional_ui as ui;
        let mut reachable = std::collections::BTreeSet::new();
        for tab in ui::RIBBON_TABS {
            for section in ribbon_groups(tab) {
                reachable.extend(section.commands.iter().map(|(id, _)| *id));
            }
        }
        for section in ui::title_bar_sections() {
            for (id, _) in section.commands {
                assert!(
                    reachable.insert(*id),
                    "{id} is on both the title bar and the ribbon"
                );
                assert!(!ui::on_shelf(id), "{id} is also in the left panel");
            }
        }
        for section in ui::SECTIONS {
            for (id, _) in section.commands {
                assert!(reachable.contains(id), "{id} lost its button");
            }
        }
        let shelf = ui::SHELF_GROUPS
            .iter()
            .chain(["Files", "Clipboard & History"].iter());
        assert_eq!(shelf.count(), ui::GROUPS.len());
        assert!(
            ui::SHELF_GROUPS
                .iter()
                .all(|group| ui::GROUPS.contains(group))
        );
        assert_eq!(super::MENU_NAMES[0], "Selection");
    }

    #[test]
    fn title_bar_tools_have_icons_and_registered_commands() {
        let commands = MeshcraftApp::command_catalog();
        let ids = super::title_tools::command_ids();
        assert_eq!(ids.len(), 21, "Home keeps its separate toggle");
        assert!(!ids.contains(&"file.home"));
        for id in ids {
            assert!(
                commands.iter().any(|command| command.id.as_str() == id),
                "{id} is registered"
            );
            assert!(crate::assets::gpui_icon(id).is_some(), "{id} has an icon");
        }
    }

    #[test]
    fn retired_viewport_frames_are_returned_for_atlas_eviction() {
        fn image() -> Arc<RenderImage> {
            Arc::new(RenderImage::new(vec![Frame::new(ImageBuffer::new(2, 2))]))
        }
        let first = image();
        let weak = Arc::downgrade(&first);
        let mut current = None;
        assert!(replace_presented_image(&mut current, &first).is_none());
        assert!(
            replace_presented_image(&mut current, &first).is_none(),
            "repainting must reuse the atlas entry"
        );
        drop(first);
        for _ in 0..1000 {
            let next = image();
            let previous = current.as_ref().unwrap().id;
            let retired =
                replace_presented_image(&mut current, &next).expect("evict previous GPU frame");
            assert_eq!(retired.id, previous);
            assert_ne!(retired.id, next.id);
            drop(retired);
            assert_eq!(
                Arc::strong_count(&next),
                2,
                "only incoming and displayed CPU frame retained"
            );
        }
        assert!(
            weak.upgrade().is_none(),
            "the initial CPU frame must be released too"
        );
    }

    #[test]
    fn palette_search_matches_all_tokens_case_insensitively_in_names_and_ids() {
        let catalog = MeshcraftApp::command_catalog();
        let line = catalog
            .iter()
            .find(|command| command.id.as_str() == "tool.builtin.line")
            .unwrap();
        assert!(palette_matches(line, ""));
        assert!(palette_matches(line, "LINE tool"));
        assert!(palette_matches(line, "tool.builtin line"));
        assert!(!palette_matches(line, "line sphere"));
    }

    #[test]
    fn command_panel_lists_every_registered_command_and_searches_category_labels() {
        let catalog = MeshcraftApp::command_catalog();
        let all = palette_commands(catalog.clone(), "");
        assert_eq!(all.len(), catalog.len());
        let ids = all
            .iter()
            .map(|c| c.id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids.len(), catalog.len());
        let wall = all
            .iter()
            .find(|c| c.id.as_str() == "tool.builtin.arch_wall")
            .unwrap();
        assert_eq!(palette_label(wall), "Architecture > Wall");
        let architecture = palette_commands(catalog.clone(), "ArChi");
        for command in catalog
            .iter()
            .filter(|c| palette_label(c).to_lowercase().contains("archi"))
        {
            assert!(architecture.iter().any(|c| c.id == command.id));
        }
        assert!(
            architecture
                .iter()
                .any(|c| c.id.as_str() == "architecture.create_wall")
        );
        assert!(all.iter().any(|c| c.id.as_str() == "tool.line"));
    }

    #[test]
    fn command_panel_navigation_uses_the_selected_filtered_row() {
        assert_eq!(palette_next(0, 0, "down"), 0);
        assert_eq!(palette_next(0, 3, "up"), 0);
        assert_eq!(palette_next(0, 3, "down"), 1);
        assert_eq!(palette_next(2, 3, "down"), 2);
        let matches = palette_commands(MeshcraftApp::command_catalog(), "tool.builtin.line");
        assert!(!matches.is_empty());
        for current in 0..matches.len() {
            assert!(palette_next(current, matches.len(), "down") < matches.len());
        }
    }

    #[test]
    fn application_window_title_contains_version_and_current_file() {
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            application_title(None),
            format!("Meshcraft {version} Untitled")
        );
        let path = std::env::temp_dir().join("A drawing – test.octd");
        assert_eq!(
            application_title(path.to_str()),
            format!("Meshcraft {version} {}", path.display())
        );
    }

    #[test]
    fn experiment_ribbon_structure_and_command_bindings_are_preserved() {
        let commands = MeshcraftApp::command_catalog();
        for tab in crate::functional_ui::RIBBON_TABS {
            let mut visible = std::collections::BTreeSet::new();
            let groups = ribbon_groups(tab);
            assert!(!groups.is_empty(), "{tab} has ribbon groups");
            for group in groups {
                assert!(
                    !group.commands.is_empty(),
                    "{tab} / {} has buttons",
                    group.title
                );
                for (id, _) in group.commands {
                    assert!(visible.insert(*id), "duplicate ribbon action {id}");
                    assert_eq!(
                        ribbon_command_for_key(id, &commands).unwrap().id.as_str(),
                        *id
                    );
                }
            }
        }

        for (key, id) in [
            ("line", "tool.builtin.line"),
            ("move", "tool.builtin.move"),
            ("copy", "edit.copy_selection"),
            ("move-copy", "tool.move_copy"),
            ("mesh-intersection", "tool.builtin.mesh_intersection"),
            ("rotate-copy-3d", "tool.rotate_copy"),
            ("make-object", "object.create_from_selection"),
            ("linear-array", "tool.builtin.copy_multiple"),
            ("planar-array", "tool.builtin.planar_translate_multiple"),
            (
                "spatial-array",
                "tool.builtin.volumetric_translate_multiple",
            ),
            ("rotational-array", "tool.builtin.rotational_array"),
            ("helical-array", "tool.builtin.helical_array"),
            ("hotspot", "hotspot.begin_placement"),
            ("wall", "tool.builtin.arch_wall"),
            ("reset-camera", "view.camera.reset"),
            ("permanent-grid", "view.grid.toggle"),
            ("guides", "view.guides.toggle"),
            ("architecture-settings", "view.architecture_settings"),
            ("hvac-settings", "view.hvac_settings"),
            ("realtime-render", "render.raytrace"),
            ("import-mesh", "import.mesh"),
            ("export-mesh", "export.mesh"),
            ("export-ifc", "export.ifc_model"),
        ] {
            let command = ribbon_command_for_key(key, &commands)
                .unwrap_or_else(|| panic!("ribbon button {key} should be connected"));
            assert_eq!(command.id.as_str(), id, "{key} binds to {id}");
        }
    }

    #[test]
    fn orbit_drag_reverses_both_axes_and_keeps_the_target_fixed() {
        let mut camera = OrbitCamera::default();
        let original_pitch = camera.pitch;
        let original_yaw = camera.yaw;

        camera.orbit_by_drag(12.0, 10.0);

        assert!(camera.pitch > original_pitch);
        assert!(camera.yaw < original_yaw);
        assert_eq!(camera.target, OrbitCamera::default().target);
        assert!(
            (camera.position().distance(camera.target) - f64::from(camera.distance)).abs() < 1.0e-5
        );
    }

    #[test]
    fn wheel_travel_translates_eye_and_target_without_changing_projection() {
        use meshcraft_core::geometry::Vec3;
        for orthographic in [false, true] {
            for eye in [None, Some(Vec3::new(4., 5., 6.))] {
                let mut camera = OrbitCamera {
                    orthographic,
                    eye,
                    ..Default::default()
                };
                let before = camera;
                let position = camera.position();
                camera.travel_by_wheel(1.);
                let movement = camera.target - before.target;
                assert!(movement.length() > 0.);
                assert!(movement.dot(before.target - position) > 0.);
                assert!(movement.cross(before.target - position).length() < 1e-9);
                assert!((camera.position() - position).distance(movement) < 1e-9);
                assert_eq!(camera.distance, before.distance);
                assert_eq!(
                    (
                        camera.yaw,
                        camera.pitch,
                        camera.up,
                        camera.field_of_view,
                        camera.orthographic
                    ),
                    (
                        before.yaw,
                        before.pitch,
                        before.up,
                        before.field_of_view,
                        before.orthographic
                    )
                );
                camera.travel_by_wheel(-1.);
                assert!(camera.target.distance(before.target) < 1e-9);
                assert!(camera.position().distance(position) < 1e-9);
            }
        }
    }

    #[test]
    fn orthographic_rays_are_parallel_and_round_trip_in_all_axis_views() {
        use meshcraft_core::geometry::Vec3;
        for id in ["top", "bottom", "left", "right", "front", "back"] {
            let (_, up, eye) = crate::viewport::OrthoView::from_id(id)
                .unwrap()
                .screen_axes();
            let camera = OrbitCamera {
                orthographic: true,
                up,
                yaw: eye.x.atan2(eye.z) as f32,
                pitch: eye.y.asin() as f32,
                ..Default::default()
            };
            let (a, direction) = camera.ray(160., 120., 800., 600.).unwrap();
            let (b, other) = camera.ray(640., 480., 800., 600.).unwrap();
            assert!(direction.distance(other) < 1e-9);
            assert!(a.distance(b) > 1.);
            for depth in [2., 10., 100.] {
                let p = super::project_point(camera, (800., 600.), a + direction * depth).unwrap();
                assert!((p.0 - 160.).abs() < 0.001 && (p.1 - 120.).abs() < 0.001);
            }
            assert!(super::project_point(camera, (800., 600.), Vec3::ZERO).is_some());
        }
    }

    #[test]
    fn leaving_a_vertical_view_keeps_perspective_and_walkthrough_camera_bases_valid() {
        use meshcraft_core::geometry::Vec3;
        for sign in [-1., 1.] {
            let mut camera = OrbitCamera {
                pitch: sign * std::f32::consts::FRAC_PI_2,
                up: Vec3::Z,
                orthographic: true,
                ..Default::default()
            };
            camera.set_perspective();
            assert!(camera.ray(400., 300., 800., 600.).is_some());
            assert!(super::project_point(camera, (800., 600.), Vec3::ZERO).is_some());
            let mut controller = crate::viewport::Viewport::default();
            controller.native_walkthrough_pose(Vec3::Y * 2., Vec3::Y * f64::from(sign));
            let (_, forward) = controller.native_walkthrough_step(
                &meshcraft_core::document::Document::new(),
                0.,
                [false; 7],
            );
            assert!(forward.cross(Vec3::Y).length() > 0.01);
        }
    }

    #[test]
    fn viewport_redraws_only_when_camera_or_layout_changes() {
        let bridge = ViewportBridge::new();
        let initial_revision = *bridge.redraw.0.lock().unwrap();

        bridge.publish_layout(ViewportLayout::default());
        bridge.publish_camera(OrbitCamera::default());
        assert_eq!(*bridge.redraw.0.lock().unwrap(), initial_revision);

        let layout = ViewportLayout {
            x: 10,
            y: 20,
            width: 640,
            height: 480,
            scale: 1.0,
        };
        bridge.publish_layout(layout);
        bridge.publish_layout(layout);
        assert_eq!(*bridge.redraw.0.lock().unwrap(), initial_revision + 1);

        let mut camera = OrbitCamera::default();
        camera.orbit_by_drag(1.0, 1.0);
        bridge.publish_camera(camera);
        assert_eq!(*bridge.redraw.0.lock().unwrap(), initial_revision + 2);
    }
}
