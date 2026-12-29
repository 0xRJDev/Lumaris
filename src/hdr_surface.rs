// Tags the window's pixels as HDR through the standard colour-management protocol
// (wp_color_manager_v1, KWin 6.2+ and others).
//
// The Vulkan driver can do this itself (an "extended sRGB linear" swapchain), but NVIDIA's
// tag has no content peak and uses the perceptual intent, and KWin then shows windowed HDR
// wrongly (it looked right only in fullscreen). So the swapchain stays "sRGB" (which the
// driver leaves untagged) and Lumaris describes the pixels itself: scRGB (linear BT.709,
// 1.0 = 80 cd/m², SDR white at 203 cd/m²), media-relative intent, with the brightest
// content it will send.
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_v1 as cm_surface, wp_color_manager_v1 as manager, wp_image_description_creator_params_v1 as creator,
    wp_image_description_v1 as desc,
};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

#[derive(Default)]
struct State {
    features: Vec<manager::Feature>,
    tfs: Vec<manager::TransferFunction>,
    primaries: Vec<manager::Primaries>,
    ready: Option<bool>,
}

pub struct HdrSurface {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    manager: manager::WpColorManagerV1,
    surface: cm_surface::WpColorManagementSurfaceV1,
    /// The peak (cd/m²) the current description was made for.
    on: Option<u32>,
}

impl HdrSurface {
    /// None when not on Wayland or the compositor can't take an scRGB description.
    pub fn new(window: &Window) -> Option<HdrSurface> {
        if std::env::var("LUMARIS_HDR_TAG").is_ok_and(|v| v == "driver") {
            return None; // testing: let the Vulkan driver tag the window
        }
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else { return None };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else { return None };
        // SAFETY: the display and surface belong to the window, which outlives this object
        // (the renderer that owns it holds the window).
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
        let qh = queue.handle();
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
        let wl_surface = WlSurface::from_id(&conn, id).ok()?;
        let manager: manager::WpColorManagerV1 = globals.bind(&qh, 1..=1, ()).ok()?;
        let mut state = State::default();
        queue.roundtrip(&mut state).ok()?;
        let usable = state.features.contains(&manager::Feature::Parametric)
            && state.features.contains(&manager::Feature::SetLuminances)
            && state.tfs.contains(&manager::TransferFunction::ExtLinear)
            && state.primaries.contains(&manager::Primaries::Srgb);
        if !usable {
            manager.destroy();
            return None;
        }
        let surface = manager.get_surface(&wl_surface, &qh, ());
        let _ = conn.flush();
        Some(HdrSurface { conn, queue, state, manager, surface, on: None })
    }

    /// Tags the pixels as scRGB with content up to `peak` cd/m² (SDR white being 203), or
    /// untags them. Applies with the next frame shown. False if the compositor refused.
    pub fn set(&mut self, on: bool, peak: f32) -> bool {
        if !on {
            if self.on.take().is_some() {
                self.surface.unset_image_description();
                let _ = self.conn.flush();
            }
            return true;
        }
        let peak = peak.round().clamp(203.0, 10000.0) as u32;
        if self.on == Some(peak) {
            return true;
        }
        let qh = self.queue.handle();
        let params = self.manager.create_parametric_creator(&qh, ());
        params.set_primaries_named(manager::Primaries::Srgb);
        params.set_tf_named(manager::TransferFunction::ExtLinear);
        // For a linear signal: 1.0 is 80 cd/m², SDR white (the reference) 203 cd/m².
        params.set_luminances(0, 80, 203);
        if self.state.features.contains(&manager::Feature::SetMasteringDisplayPrimaries) {
            params.set_mastering_luminance(50, peak); // 0.005 .. peak cd/m²
        }
        params.set_max_cll(peak);
        params.set_max_fall(peak.min(400));
        self.state.ready = None;
        let d = params.create(&qh, ());
        while self.state.ready.is_none() {
            if self.queue.blocking_dispatch(&mut self.state).is_err() {
                return false;
            }
        }
        if self.state.ready != Some(true) {
            d.destroy();
            return false;
        }
        let intent = match std::env::var("LUMARIS_HDR_INTENT").unwrap_or_default().as_str() {
            "perceptual" => manager::RenderIntent::Perceptual,
            "absolute" => manager::RenderIntent::Absolute,
            _ => manager::RenderIntent::Relative,
        };
        self.surface.set_image_description(&d, intent);
        d.destroy(); // the surface keeps what it was given
        self.on = Some(peak);
        let _ = self.conn.flush();
        true
    }
}

impl Drop for HdrSurface {
    fn drop(&mut self) {
        self.surface.destroy();
        self.manager.destroy();
        let _ = self.conn.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<manager::WpColorManagerV1, ()> for State {
    fn event(s: &mut Self, _: &manager::WpColorManagerV1, e: manager::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            manager::Event::SupportedFeature { feature: wayland_client::WEnum::Value(f) } => s.features.push(f),
            manager::Event::SupportedTfNamed { tf: wayland_client::WEnum::Value(t) } => s.tfs.push(t),
            manager::Event::SupportedPrimariesNamed { primaries: wayland_client::WEnum::Value(p) } => s.primaries.push(p),
            _ => {}
        }
    }
}

impl Dispatch<cm_surface::WpColorManagementSurfaceV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &cm_surface::WpColorManagementSurfaceV1,
        _: cm_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<creator::WpImageDescriptionCreatorParamsV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &creator::WpImageDescriptionCreatorParamsV1,
        _: creator::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<desc::WpImageDescriptionV1, ()> for State {
    fn event(s: &mut Self, _: &desc::WpImageDescriptionV1, e: desc::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            desc::Event::Ready { .. } => s.ready = Some(true),
            desc::Event::Failed { cause, msg } => {
                eprintln!("lumaris: the compositor refused the HDR description ({cause:?}: {msg})");
                s.ready = Some(false);
            }
            _ => {}
        }
    }
}
