//! Handles on the selection (direct interaction): with no tool running, a selected flat face
//! shows an arrow, and selected edges show a knob. Dragging the face's arrow extrudes the face
//! (Press Pull: out joins, into the body cuts); dragging the edges' knob rounds them (Fillet),
//! or bevels them (Chamfer) when the small switch beside it is on Chamfer or Alt is held as the
//! drag starts. The drag opens the same window the toolbar's command does, follows the pointer
//! in its value and runs OK when the button goes up, so the result is an ordinary feature in the
//! timeline and one undo step. A click on a handle without a drag only opens the window, to type
//! the value and confirm it with Enter. Esc during the drag cancels the window, as it always does.
//!
//! The handles show only while Preferences › Tools › Direct interaction is on, as the face pull
//! of `drag_extrude` does.

use cad_values::Vec3;
use egui::{Pos2, Sense, Stroke, vec2};
use solidcraft_engine::Sel;

use crate::SolveApp;
use crate::dialogs::{Kind, planar_face};
use crate::viewport::Proj;

/// The arrow's length on screen, in points.
const ARROW_PX: f32 = 56.0;
/// Half the side of the square a press takes the handle in.
const GRAB: f32 = 13.0;
/// The knob's radius.
const KNOB: f32 = 6.0;

/// What the selection is that a handle stands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// One flat face: Press Pull.
    Face,
    /// One or more edges: Fillet or Chamfer.
    Edges,
}

/// A drag on a handle that has opened its window.
#[derive(Clone, Debug)]
struct Drag {
    target: Target,
    /// Where on the model the handle stands, and the way a larger value goes.
    base: Vec3,
    dir: Vec3,
    /// Where along `dir` the press was: the value is measured from here.
    grab: f64,
    /// The step the value snaps to, taken when the drag started.
    step: f64,
    /// The value moved off zero: letting go runs OK.
    moved: bool,
}

#[derive(Debug, Default)]
pub struct State {
    drag: Option<Drag>,
    /// Edges are chamfered instead of filleted (the switch beside the knob).
    pub(crate) chamfer: bool,
}

/// A drag on a selection handle is running.
pub fn dragging(app: &SolveApp) -> bool {
    app.viewport.selection_handles.drag.is_some()
}

/// Whether handles may show now: the setting is on and nothing else is running.
fn available(app: &SolveApp) -> bool {
    app.preferences.direct_interaction
        && app.dialog.is_none()
        && app.tool.is_none()
        && crate::sketch_view::active_sketch(app).is_none()
        && !app.session.assembling()
}

/// The handle for the selection: what it works on, where it stands and the way it points.
fn target(app: &SolveApp) -> Option<(Target, Vec3, Vec3)> {
    let sel = &app.session.selection;
    match sel.as_slice() {
        [Sel::Face { body, index, point }] => {
            let (_, n) = planar_face(&app.session, body, *index)?;
            Some((Target::Face, *point, n))
        }
        [.., Sel::Edge { body, index, point }] if sel.iter().all(|s| matches!(s, Sel::Edge { .. })) => {
            let st = crate::open_meshing::session_world(&app.session);
            let dir = st.body(body).and_then(|b| crate::canvas::blend_grow_dir(&b.mesh(), *index, *point))?;
            Some((Target::Edges, *point, dir))
        }
        _ => None,
    }
}

/// The command a handle on `target` starts.
fn command(target: Target, chamfer: bool) -> &'static str {
    match target {
        Target::Face => "solid.press_pull",
        Target::Edges if chamfer => "solid.chamfer",
        Target::Edges => "solid.fillet",
    }
}

/// Open the window for `target` on the selection; false when it did not open as expected.
fn open(app: &mut SolveApp, target: Target, chamfer: bool) -> bool {
    app.start(command(target, chamfer));
    match (target, app.dialog.as_ref().map(|d| &d.kind)) {
        (Target::Face, Some(Kind::Extrude { .. })) => true,
        (Target::Edges, Some(Kind::Fillet { chamfer: c, .. })) => *c == chamfer,
        _ => false,
    }
}

/// Write the value dragged to `travelled` into the open window.
fn write(app: &mut SolveApp, drag: &Drag, travelled: f64) {
    let free = crate::tool_modifiers::manipulator_free();
    let v = if free { travelled } else { (travelled / drag.step).round() * drag.step };
    let decimals = app.preferences.length_decimals;
    let doc = &app.session.doc;
    let text = |mm: f64| {
        if free { crate::canvas::format_len(doc, mm) } else { crate::canvas::format_len_drag(doc, mm, drag.step, decimals) }
    };
    match (drag.target, app.dialog.as_mut().map(|d| &mut d.kind)) {
        (Target::Face, Some(Kind::Extrude { distance, direction, .. })) => {
            // A reversed extrude measures its distance against the normal.
            let sign = if matches!(*direction, 1 | crate::dialogs::TWO_SIDES_REVERSED) { -1.0 } else { 1.0 };
            *distance = text(v * sign);
        }
        (Target::Edges, Some(Kind::Fillet { radius, .. })) => {
            // A blend has a size above zero: a drag the other way keeps the smallest step.
            *radius = text(v.max(drag.step));
        }
        _ => {}
    }
}

/// Paint the handle for the selection and take drags on it. `camera_drag`: a camera gesture
/// on the primary button is running in the view (`insert_handles` takes it the same way).
pub fn show(app: &mut SolveApp, ui: &mut egui::Ui, proj: &Proj, camera_drag: Option<egui::Id>) {
    let running = app.viewport.selection_handles.drag.clone();
    // The window closed under the drag (Esc, or it refused to open as the handle's): it is over.
    if let Some(drag) = &running
        && !matches!(
            (drag.target, app.dialog.as_ref().map(|d| &d.kind)),
            (Target::Face, Some(Kind::Extrude { .. })) | (Target::Edges, Some(Kind::Fillet { .. }))
        )
    {
        app.viewport.selection_handles.drag = None;
        return;
    }
    let shown = if let Some(drag) = &running {
        Some((drag.target, drag.base, drag.dir))
    } else if available(app) {
        target(app)
    } else {
        None
    };
    let Some((kind, base, dir)) = shown else { return };
    let Some(bs) = proj.to_screen(base) else { return };
    // The way the arrow points on screen, and how many millimetres its drawn length is.
    let Some(screen_dir) = proj.to_screen(base + dir).map(|p| p - bs).filter(|v| v.length() > 1e-3) else { return };
    let u = screen_dir / screen_dir.length();
    let tip = bs + u * ARROW_PX;
    let t = solidcraft_theme::Tokens::get();
    let id = egui::Id::unique(("sc_selection_handle", kind == Target::Face));
    let grab = egui::Rect::from_center_size(tip, vec2(GRAB * 2.0, GRAB * 2.0)).union(egui::Rect::from_two_pos(bs, tip).expand(5.0));
    let response = crate::motion::handle(ui, grab, id, Sense::click_and_drag());
    let hovered = response.hovered();
    crate::scenario::publish_handle(if kind == Target::Face { "selection:extrude" } else { "selection:blend" }, tip);
    if let Some(viewport) = camera_drag {
        if response.dragged_by(egui::PointerButton::Primary) {
            ui.ctx().set_dragged_id(viewport);
        }
    } else {
        let response = response.on_hover_cursor(egui::CursorIcon::Grab);
        let chamfer = app.viewport.selection_handles.chamfer != ui.input(|i| i.modifiers.alt);
        if response.drag_started_by(egui::PointerButton::Primary)
            && running.is_none()
            && let Some(at) = response.interact_pointer_pos()
            && let Some(grab_at) = crate::canvas::along(proj, at, base, dir)
            && open(app, kind, chamfer)
        {
            let step = crate::canvas::snap_step(app.cam.half_height());
            app.viewport.selection_handles.drag = Some(Drag { target: kind, base, dir, grab: grab_at, step, moved: false });
        } else if response.clicked() && running.is_none() {
            // A click only opens the window: type the value there, Enter runs OK.
            open(app, kind, chamfer);
        }
        // The release frame carries the last move too: it counts, or a quick drag stops short.
        if (response.dragged_by(egui::PointerButton::Primary) || response.drag_stopped_by(egui::PointerButton::Primary))
            && let Some(mut drag) = app.viewport.selection_handles.drag.clone()
            && let Some(p) = response.interact_pointer_pos()
            && let Some(v) = crate::canvas::along(proj, p, drag.base, drag.dir)
        {
            let travelled = v - drag.grab;
            if travelled.abs() >= drag.step * 0.5 {
                drag.moved = true;
            }
            write(app, &drag, travelled);
            app.viewport.selection_handles.drag = Some(drag);
        }
        if response.drag_stopped() || (dragging(app) && !ui.input(|i| i.pointer.primary_down())) {
            if app.viewport.selection_handles.drag.take().is_some_and(|d| d.moved) {
                crate::dialogs::confirm(app);
            }
            return;
        }
    }
    if running.is_some() {
        // The window's own arrow shows the value while the drag runs.
        return;
    }
    let ink = if hovered { t.accent } else { t.manipulator };
    let painter = ui.painter().clone();
    let stroke = Stroke::new(2.0, ink);
    match kind {
        Target::Face => {
            painter.line_segment([bs, tip - u * 9.0], stroke);
            let side = vec2(-u.y, u.x) * 6.0;
            painter.add(egui::Shape::convex_polygon(vec![tip, tip - u * 12.0 + side, tip - u * 12.0 - side], ink, Stroke::NONE));
            painter.circle(bs, 3.0, ink, Stroke::NONE);
        }
        Target::Edges => {
            painter.line_segment([bs, tip], Stroke::new(1.5, ink));
            painter.circle(tip, KNOB, t.overlay, stroke);
            painter.circle(bs, 3.0, ink, Stroke::NONE);
            switch(app, ui, tip + vec2(GRAB + 6.0, -GRAB));
        }
    }
}

/// The small Fillet / Chamfer switch beside the edges' knob.
fn switch(app: &mut SolveApp, ui: &mut egui::Ui, at: Pos2) {
    let labels = [app.tr_command("solid.fillet", "Fillet").to_owned(), app.tr_command("solid.chamfer", "Chamfer").to_owned()];
    let t = solidcraft_theme::Tokens::get();
    let font = egui::FontId::proportional(t.font_body);
    let painter = ui.painter().clone();
    let mut x = at.x;
    for (i, label) in labels.into_iter().enumerate() {
        let on = app.viewport.selection_handles.chamfer == (i == 1);
        let galley = painter.layout_no_wrap(label, font.clone(), if on { t.text } else { t.text_dim });
        let rect = egui::Rect::from_min_size(egui::pos2(x, at.y), galley.size()).expand2(vec2(6.0, 3.0));
        let response = crate::motion::handle(ui, rect, egui::Id::unique(("sc_selection_blend_kind", i)), Sense::click());
        crate::scenario::publish_handle(if i == 0 { "selection:fillet" } else { "selection:chamfer" }, rect.center());
        let fill = if on { t.overlay } else { t.overlay.gamma_multiply(0.7) };
        painter.rect(rect, 4.0, fill, Stroke::new(1.0, if on || response.hovered() { t.accent } else { t.text_dim }), egui::StrokeKind::Inside);
        painter.galley(rect.min + vec2(6.0, 3.0), galley, t.text);
        if response.clicked() {
            app.viewport.selection_handles.chamfer = i == 1;
        }
        x = rect.max.x + 4.0;
    }
}

#[cfg(test)]
mod tests {
    use crate::scenario::Harness;
    use serde_json::json;
    use solidcraft_engine::doc::FeatureKind;
    use solidcraft_engine::geom::prelude::*;

    /// A 20 x 20 x 10 box seen from the home view, with Direct interaction on.
    fn box_in_view() -> Harness {
        let mut h = Harness::new();
        h.app.home.open = false;
        h.app.preferences.direct_interaction = true;
        h.app.run("solid.box", json!({"length":20,"width":20,"height":10,"corner":[0,0,0]})).unwrap();
        h.step(&json!({"call":"ui.view","params":{"view":"home"}})).unwrap();
        h.step(&json!({"call":"ui.view","params":{"view":"fit"}})).unwrap();
        h.settle();
        h
    }

    fn top(h: &Harness) -> f64 {
        let st = h.app.session.world_state().unwrap();
        st.bodies.iter().map(|b| b.mesh().bounds().max.z).fold(f64::MIN, f64::max)
    }

    /// Drag the handle `name` by `dy` screen points upward, then let the window apply.
    fn pull(h: &mut Harness, name: &str, dx: f64, dy: f64) {
        let [x, y] = h.at(&json!({"handle": name})).unwrap_or_else(|e| panic!("{name} is shown: {e}"));
        h.step(&json!({"drag":[[x, y],[x + dx * 0.3, y - dy * 0.3],[x + dx, y - dy]],"steps":12})).unwrap();
        for _ in 0..600 {
            if h.app.dialog.is_none() {
                break;
            }
            h.frames(1);
        }
    }

    #[test]
    fn a_selected_face_shows_an_arrow_that_extrudes_on_release_and_undoes_in_one_step() {
        let mut h = box_in_view();
        let features = h.app.session.doc.features.len();
        h.step(&json!({"click":{"world":[10,10,10]}})).unwrap();
        h.frames(2);
        pull(&mut h, "selection:extrude", 0.0, 60.0);
        assert!(h.app.dialog.is_none(), "the release applied it: {:?}", h.app.dialog.as_ref().and_then(|d| d.error.clone()));
        // Press Pull is the toolbar's: a sketch on the face and an Extrude from it.
        assert!(h.app.session.doc.features.len() > features, "new features in the timeline");
        assert!(matches!(h.app.session.doc.features.last().map(|f| &f.kind), Some(FeatureKind::Extrude { .. })), "an Extrude ends the timeline");
        assert!(top(&h) > 11.0, "the top went up: {}", top(&h));
        h.app.run("edit.undo", json!({})).unwrap();
        h.settle();
        assert!((top(&h) - 10.0).abs() < 1e-6, "one undo puts it back: {}", top(&h));
    }

    #[test]
    fn a_handle_needs_the_setting_and_a_click_on_it_only_opens_the_window() {
        let mut h = box_in_view();
        h.app.preferences.direct_interaction = false;
        h.step(&json!({"click":{"world":[10,10,10]}})).unwrap();
        h.frames(2);
        assert!(h.at(&json!({"handle":"selection:extrude"})).is_err(), "no handle with the setting off");
        h.app.preferences.direct_interaction = true;
        h.frames(2);
        h.step(&json!({"click":{"handle":"selection:extrude"}})).unwrap();
        h.frames(2);
        assert!(matches!(h.app.dialog.as_ref().map(|d| &d.kind), Some(crate::dialogs::Kind::Extrude { .. })), "the Extrude window is open");
        h.step(&json!({"key":"Escape"})).unwrap();
        h.frames(2);
        assert!(h.app.dialog.is_none(), "Esc cancels");
        assert!((top(&h) - 10.0).abs() < 1e-6);
    }

    #[test]
    fn selected_edges_fillet_or_chamfer_by_dragging_their_knob() {
        for chamfer in [false, true] {
            let mut h = box_in_view();
            h.step(&json!({"click":{"world":[10,0,10]}})).unwrap();
            h.frames(2);
            assert!(matches!(h.app.session.selection.as_slice(), [solidcraft_engine::Sel::Edge { .. }]), "an edge is picked");
            if chamfer {
                h.step(&json!({"click":{"handle":"selection:chamfer"}})).unwrap();
                h.frames(2);
            }
            let [x, y] = h.at(&json!({"handle":"selection:blend"})).unwrap();
            let [bx, by] = h.at(&json!({"world":[10,0,10]})).unwrap();
            // Along the knob's line, away from the edge: the size grows.
            let (dx, dy) = ((x - bx) * 0.5, -(y - by) * 0.5);
            pull(&mut h, "selection:blend", dx, dy);
            assert!(h.app.dialog.is_none(), "chamfer {chamfer}: applied: {:?}", h.app.dialog.as_ref().and_then(|d| d.error.clone()));
            let last = h.app.session.doc.features.last().map(|f| f.kind.clone());
            match last {
                Some(FeatureKind::Fillet { .. }) if !chamfer => {}
                Some(FeatureKind::Chamfer { .. }) if chamfer => {}
                other => panic!("chamfer {chamfer}: last feature {other:?}"),
            }
        }
    }
}
