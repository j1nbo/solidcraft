//! Direct interaction on the selection: with no tool running, what is selected shows its size at
//! once, in a pill beside a double arrow in the view, and the pill changes it.
//!
//! - A selected flat face shows how thick its wall is (to the nearest flat face of its body
//!   behind it, facing the other way), "Total". Type or drag a new thickness and the face moves
//!   to give the wall that thickness. "Offset" instead takes how far the face moves. Either way
//!   the result is an Offset Face feature in the timeline.
//! - A selected round or bevel (its face, or an edge on it) shows its size, "R1 mm". The value
//!   edits that Fillet or Chamfer feature in the timeline; nothing is added on top.
//! - Selected sharp edges show the same arrow with no size yet: dragged out of the body it rounds
//!   them (Fillet), into the body it bevels them (Chamfer); a negative value typed bevels too.
//!
//! Click the pill or just type digits to edit the value; drags snap to whole millimetres (tenths
//! with the free-drag modifier). Enter, or a click anywhere else in the view, applies it as one
//! undo step; Esc drops it.
//!
//! A small menu ([`entries`]) beside the selection lists the operations that fit it; a
//! right-click lists the same at the top of the view's menu. All of it shows only while
//! Preferences › Tools › Direct interaction is on.

use cad_values::Vec3;
use egui::{Pos2, Rect, Sense, Stroke, vec2};
use serde_json::json;
use solidcraft_engine::Sel;
use solidcraft_engine::doc::FeatureKind;
use solidcraft_engine::doc::expr::Kind as ValueKind;

use crate::SolveApp;
use crate::dialogs::{Kind, planar_face};
use crate::viewport::Proj;

/// The double arrow's half length on screen, in points (constant whatever the zoom).
const ARROW_PX: f32 = 30.0;
/// How far round the arrow a press takes it.
const GRAB: f32 = 16.0;
/// The arrows' line width.
const LINE: f32 = 3.5;
/// Below this share of [`ARROW_PX`] on screen the arrow looks along the view: it is drawn
/// upright instead, and dragged up and down.
const FACE_ON: f32 = 0.3;
/// The pill's and the menu's height, and the space between the selection and its menu.
const CHIP_H: f32 = 28.0;
/// A whole millimetre a step while dragging; a tenth with the free-drag modifier.
const STEP_MM: f64 = 1.0;
/// The value box's id.
const VALUE_ID: &str = "sc_selection_value";

/// What the selection is that the pill sizes.
#[derive(Clone, Debug, PartialEq)]
enum Subject {
    /// A flat face of `body` at `point`, facing `normal`; `thickness` of its wall when a face
    /// behind it faces the other way.
    Face { body: String, face: usize, point: Vec3, normal: Vec3, thickness: Option<f64> },
    /// The round or bevel `feature` made, `size` now, picked at `point`.
    Blend { feature: u64, chamfer: bool, size: f64, point: Vec3 },
    /// Sharp edges, picked at `points`; the arrow stands at `point` and points out of the body.
    Edges { points: Vec<Vec3>, point: Vec3, out: Vec3 },
}

impl Subject {
    /// Where the arrow stands, and the way a larger value goes (`None`: across the screen).
    fn arrow(&self) -> (Vec3, Option<Vec3>) {
        match self {
            Self::Face { point, normal, .. } => (*point, Some(*normal)),
            Self::Blend { point, .. } => (*point, None),
            Self::Edges { point, out, .. } => (*point, Some(*out)),
        }
    }
}

/// A value being typed or dragged for a subject, not applied yet.
#[derive(Clone, Debug)]
struct Pending {
    subject: Subject,
    text: String,
    /// The value box takes the keyboard next frame, its text selected (`true`) or the cursor
    /// after what was typed (`false`).
    focus: Option<bool>,
}

/// A drag on the arrow.
#[derive(Clone, Debug)]
struct Drag {
    /// Where along the arrow's way the press was, where on screen, and millimetres per point.
    grab: f64,
    press: Pos2,
    mm_per_px: f64,
    /// The arrow looked along the view: up and down the screen moves it.
    face_on: bool,
}

#[derive(Debug, Default)]
pub struct State {
    drag: Option<Drag>,
    pending: Option<Pending>,
    /// A face's pill takes how far it moves, not the wall's thickness.
    pub(crate) offset_mode: bool,
    /// New blends on sharp edges are bevels.
    pub(crate) chamfer_mode: bool,
    /// The open window was started from the menu: a click on empty space in the view finishes it.
    pub(crate) direct: bool,
    /// Where the primary button last went up in the view, and where it was when the selection
    /// last changed: the menu sits there when the selection has no arrow.
    release: Option<Pos2>,
    seen: Vec<Sel>,
    anchor: Option<Pos2>,
}

/// A drag on a selection handle is running.
pub fn dragging(app: &SolveApp) -> bool {
    app.viewport.selection_handles.drag.is_some()
}

/// A value typed in a pill waits to be applied.
pub(crate) fn editing(app: &SolveApp) -> bool {
    app.viewport.selection_handles.pending.is_some()
}

/// The open window was started by direct interaction: a click on empty space finishes it.
pub(crate) fn direct_session(app: &SolveApp) -> bool {
    app.viewport.selection_handles.direct && app.dialog.is_some()
}

/// Mark the window just opened as direct: folded to its header, its value box given the keyboard.
pub(crate) fn make_direct(app: &mut SolveApp) {
    let Some(d) = app.dialog.as_mut() else { return };
    app.viewport.selection_handles.direct = true;
    if matches!(d.kind, Kind::Extrude { .. } | Kind::Fillet { .. }) {
        d.collapsed = true;
    }
    d.focus = true;
}

/// Whether handles and the menu may show now: the setting is on and nothing else is running.
fn available(app: &SolveApp) -> bool {
    app.preferences.direct_interaction
        && app.dialog.is_none()
        && app.tool.is_none()
        && app.applying.is_none()
        && crate::sketch_view::active_sketch(app).is_none()
        && !app.session.assembling()
        && !crate::drawing_workspace::active(app)
}

/// The round or bevel a face of `body` is, with its size now.
fn blend_of_face(app: &SolveApp, body: &str, face: usize) -> Option<(u64, bool, f64)> {
    let id = crate::dialogs::blend_feature(&app.session, body, face)?;
    let (chamfer, size) = match &app.session.doc.feature(id)?.kind {
        FeatureKind::Fillet { radius, .. } => (false, radius),
        FeatureKind::Chamfer { distance, .. } => (true, distance),
        _ => return None,
    };
    let size = app.session.doc.eval(size.as_str(), ValueKind::Length).ok()?;
    Some((id, chamfer, size))
}

/// What the selection is, for the pill.
fn subject(app: &SolveApp) -> Option<Subject> {
    let sel = &app.session.selection;
    let st = crate::open_meshing::session_world(&app.session);
    match sel.as_slice() {
        [Sel::Face { body, index, point }] => {
            if let Some((feature, chamfer, size)) = blend_of_face(app, body, *index) {
                return Some(Subject::Blend { feature, chamfer, size, point: *point });
            }
            let (_, normal) = planar_face(&app.session, body, *index)?;
            let b = st.body(body)?;
            let faces = (0..b.body.face_count()).filter(|f| f != index).filter_map(|f| planar_face(&app.session, body, f));
            let thickness = cad_geom::plane_geom::wall_thickness(*point, normal, faces);
            Some(Subject::Face { body: body.clone(), face: *index, point: *point, normal, thickness })
        }
        [.., Sel::Edge { body, index, point }] if sel.iter().all(|s| matches!(s, Sel::Edge { .. })) => {
            let b = st.body(body)?;
            // An edge on a round or bevel is that blend's.
            if sel.len() == 1
                && let Some((feature, chamfer, size)) = b
                    .mesh()
                    .edge_faces
                    .get(*index)
                    .and_then(|faces| faces.iter().find_map(|f| usize::try_from(*f).ok().and_then(|f| blend_of_face(app, body, f))))
            {
                return Some(Subject::Blend { feature, chamfer, size, point: *point });
            }
            let out = crate::canvas::edge_out_dir(&b.mesh(), *index, *point)?;
            let points = sel.iter().filter_map(|s| if let Sel::Edge { point, .. } = s { Some(*point) } else { None }).collect();
            Some(Subject::Edges { points, point: *point, out })
        }
        _ => None,
    }
}

/// The operations that fit the selection, as command ids, in the order the menu lists them.
pub(crate) fn entries(app: &SolveApp) -> Vec<&'static str> {
    let sel = &app.session.selection;
    let count = |f: fn(&Sel) -> bool| sel.iter().filter(|s| f(s)).count();
    let faces = count(|s| matches!(s, Sel::Face { .. }));
    let edges = count(|s| matches!(s, Sel::Edge { .. }));
    let profiles = count(|s| matches!(s, Sel::Profile { .. }));
    let curves = count(|s| matches!(s, Sel::SketchCurve { .. } | Sel::ExternalSketchCurve { .. }));
    let bodies = count(|s| matches!(s, Sel::Body { .. } | Sel::Occurrence { .. }));
    let n = sel.len();
    let flat = || sel.iter().all(|s| matches!(s, Sel::Face { body, index, .. } if planar_face(&app.session, body, *index).is_some()));
    match () {
        _ if n == 0 => Vec::new(),
        _ if faces == n && flat() => vec!["solid.press_pull", "solid.offset_face", "solid.transform_face", "solid.shell"],
        _ if faces == n => vec!["solid.offset_face", "solid.transform_face", "solid.shell"],
        _ if edges == n => vec!["solid.fillet", "solid.chamfer"],
        _ if profiles == n && n == 1 => vec!["solid.extrude", "solid.revolve"],
        _ if profiles == n => vec!["solid.extrude", "solid.loft", "solid.revolve"],
        _ if profiles == 1 && edges + curves == n - 1 => vec!["solid.sweep", "solid.revolve"],
        _ if bodies == n => vec!["solid.move", "solid.pattern.rectangular", "solid.pattern.circular", "solid.mirror"],
        _ => Vec::new(),
    }
}

/// Start `cmd` on the selection as a direct operation; false when no window opened.
pub(crate) fn start(app: &mut SolveApp, cmd: &str) -> bool {
    app.viewport.selection_handles.pending = None;
    app.start(cmd);
    if app.dialog.is_none() {
        return false;
    }
    make_direct(app);
    true
}

/// The step a drag snaps to now.
fn step() -> f64 {
    if crate::tool_modifiers::manipulator_free() { STEP_MM / 10.0 } else { STEP_MM }
}

/// A length for the pill: "3 mm" ("3毫米" in Chinese), in the design's unit.
fn pretty(app: &SolveApp, mm: f64) -> String {
    let shown = crate::length_input::shown(&app.session.doc, mm);
    match shown.strip_suffix(" mm") {
        Some(number) => tr!("ui.direct_length_mm", value = number),
        None => shown,
    }
}

/// A length to type over: the number alone, in the design's unit.
fn editable(app: &SolveApp, mm: f64) -> String {
    let shown = crate::length_input::shown(&app.session.doc, mm);
    let unit = format!(" {}", crate::length_input::unit(&app.session.doc));
    shown.strip_suffix(unit.as_str()).map_or_else(|| shown.clone(), str::to_owned)
}

/// The value the pill shows for `subject` when nothing has been typed, as text to edit.
fn current(app: &SolveApp, subject: &Subject) -> String {
    match subject {
        Subject::Face { thickness: Some(t), .. } if !app.viewport.selection_handles.offset_mode => editable(app, *t),
        Subject::Face { .. } | Subject::Edges { .. } => "0".into(),
        Subject::Blend { size, .. } => editable(app, *size),
    }
}

/// What the pill reads for `subject` with `text` typed (or nothing).
fn label(app: &SolveApp, subject: &Subject, text: Option<&str>) -> String {
    let value = text.map_or_else(|| current(app, subject), str::to_owned);
    let mm = crate::length_input::eval(&app.session.doc, &value, ValueKind::Length).ok();
    let shown = mm.map_or_else(|| value.clone(), |v| pretty(app, v));
    let round = match subject {
        Subject::Blend { chamfer, .. } => !chamfer,
        Subject::Edges { .. } => !app.viewport.selection_handles.chamfer_mode && !mm.is_some_and(|v| v < 0.0),
        Subject::Face { .. } => false,
    };
    if round { format!("R{shown}") } else { shown }
}

/// The value a drag `travel` millimetres along the arrow gives `subject`, snapped.
fn dragged(app: &mut SolveApp, subject: &Subject, travel: f64) -> f64 {
    let step = step();
    let snap = |v: f64| (v / step).round() * step;
    match subject {
        Subject::Face { thickness: Some(t), .. } if !app.viewport.selection_handles.offset_mode => snap(t + travel).max(step),
        Subject::Face { .. } => snap(travel),
        Subject::Blend { size, .. } => snap(size + travel).max(step),
        Subject::Edges { .. } => {
            // Out of the body rounds, into it bevels.
            let v = snap(travel);
            app.viewport.selection_handles.chamfer_mode = v < 0.0;
            v.abs().max(step)
        }
    }
}

/// How far a face moves for the value `v` typed in its pill.
fn face_move(app: &SolveApp, thickness: Option<f64>, v: f64) -> f64 {
    match thickness {
        Some(t) if !app.viewport.selection_handles.offset_mode => v - t,
        _ => v,
    }
}

/// Apply `text` to `subject`: one feature added or edited, one undo step.
fn apply(app: &mut SolveApp, subject: &Subject, text: &str) {
    let v = match crate::length_input::eval(&app.session.doc, text, ValueKind::Length) {
        Ok(v) if v.is_finite() => v,
        Ok(_) => return,
        Err(e) => {
            app.set_status(e.to_string(), true);
            return;
        }
    };
    let chamfer_mode = app.viewport.selection_handles.chamfer_mode;
    let len = |mm: f64| crate::length_input::model(&app.session.doc, mm);
    let (id, params) = match subject {
        Subject::Face { body, point, thickness, .. } => {
            let by = face_move(app, *thickness, v);
            if by.abs() < 1e-9 {
                return;
            }
            ("solid.offset_face", json!({"faces": [[point.x, point.y, point.z]], "body": body, "distance": len(by)}))
        }
        Subject::Blend { feature, chamfer, size, .. } => {
            if v <= 0.0 || (v - size).abs() < 1e-9 {
                return;
            }
            let field = if *chamfer { "distance" } else { "radius" };
            ("timeline.edit", json!({"feature": feature, "set": {field: len(v)}}))
        }
        Subject::Edges { points, .. } => {
            if v.abs() < 1e-9 {
                return;
            }
            let edges: Vec<_> = points.iter().map(|p| json!([p.x, p.y, p.z])).collect();
            if v < 0.0 || chamfer_mode {
                ("solid.chamfer", json!({"edges": edges, "distance": len(v.abs())}))
            } else {
                ("solid.fillet", json!({"edges": edges, "radius": len(v)}))
            }
        }
    };
    match app.run(id, params) {
        // What was picked has moved or gone: pick again to size it again.
        Ok(_) => crate::viewport::select(app, None, false, false),
        Err(e) => app.set_status(e, true),
    }
}

/// Keep where the selection was made: the last release in the view when it changed.
fn note_selection(app: &mut SolveApp, ui: &egui::Ui, proj: &Proj) {
    let (released, at) = ui.input(|i| (i.pointer.primary_released(), i.pointer.interact_pos()));
    let state = &mut app.viewport.selection_handles;
    if released && let Some(p) = at.filter(|p| proj.rect.contains(*p)) {
        state.release = Some(p);
    }
    if state.seen != app.session.selection {
        state.seen = app.session.selection.clone();
        state.anchor = state.release;
        state.pending = None;
    }
}

/// Where the arrow is on screen: its middle, its unit direction, and millimetres per point there.
struct Drawn {
    mid: Pos2,
    u: egui::Vec2,
    mm_per_px: f64,
    face_on: bool,
}

fn place(proj: &Proj, base: Vec3, dir: Option<Vec3>) -> Option<Drawn> {
    let mid = proj.to_screen(base)?;
    let mm_per_px = crate::gizmo::mm_per_px(proj, base)?;
    let Some(dir) = dir else { return Some(Drawn { mid, u: vec2(1.0, 0.0), mm_per_px, face_on: false }) };
    let shown = proj.to_screen(base + dir * (mm_per_px * f64::from(ARROW_PX))).map(|p| p - mid);
    Some(match shown.filter(|v| v.length() > ARROW_PX * FACE_ON) {
        Some(v) => Drawn { mid, u: v / v.length(), mm_per_px, face_on: false },
        // Looking along the arrow: it stands upright, and up and down the screen moves it.
        None => Drawn { mid, u: vec2(0.0, -1.0), mm_per_px, face_on: true },
    })
}

/// Paint the pill and the menu for the selection and take drags, clicks and typing on them.
/// `camera_drag`: a camera gesture on the primary button is running in the view
/// (`insert_handles` takes it the same way).
pub fn show(app: &mut SolveApp, ui: &mut egui::Ui, proj: &Proj, camera_drag: Option<egui::Id>) {
    if app.dialog.is_none() {
        app.viewport.selection_handles.direct = false;
    }
    // Esc drops what was typed or dragged and keeps the selection; the text box may already
    // have let go of the key's focus, so it is caught here for all of the pill.
    if app.viewport.selection_handles.pending.is_some() && !app.esc_handled && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.esc_handled = true;
        app.viewport.selection_handles.pending = None;
        app.viewport.selection_handles.drag = None;
        ui.memory_mut(|m| m.surrender_focus(egui::Id::unique(VALUE_ID)));
    }
    let before = app.viewport.selection_handles.pending.clone();
    note_selection(app, ui, proj);
    if !available(app) {
        app.viewport.selection_handles.drag = None;
        app.viewport.selection_handles.pending = None;
        return;
    }
    // A click elsewhere in the view picked something else: what was typed applies first.
    if let Some(p) = before.filter(|_| app.viewport.selection_handles.pending.is_none()) {
        apply(app, &p.subject, &p.text);
        return;
    }
    let pending = app.viewport.selection_handles.pending.clone();
    let shown = match &pending {
        Some(p) => Some(p.subject.clone()),
        None => subject(app),
    };
    let mut taken = Vec::new();
    let pill_shown = match shown {
        Some(subject) => pill(app, ui, proj, camera_drag, &subject, &mut taken).is_some(),
        None => {
            app.viewport.selection_handles.drag = None;
            false
        }
    };
    let mut column_shown = false;
    if !dragging(app) && camera_drag.is_none() && app.viewport.context_menu.is_none() {
        let rect = column(app, ui, proj);
        column_shown = rect.is_some();
        taken.extend(rect);
    }
    let hint = if pill_shown {
        Some(tr!("ui.direct_hint_value"))
    } else if column_shown && !app.session.selection.is_empty() {
        Some(tr!("ui.direct_hint_tools"))
    } else {
        None
    };
    if let Some(hint) = hint {
        toast(app, ui, proj, hint);
    }
    // A click on empty space in the view applies what was typed.
    if let Some(p) = app.viewport.selection_handles.pending.clone()
        && p.focus.is_none()
        && ui.input(|i| i.pointer.primary_clicked())
        && let Some(at) = ui.input(|i| i.pointer.interact_pos())
        && proj.rect.contains(at)
        && !taken.iter().any(|r| r.contains(at))
    {
        app.viewport.selection_handles.pending = None;
        apply(app, &p.subject, &p.text);
    }
}

/// The double arrow and the value pill for `subject`. Pushes the screen areas it took onto
/// `taken`; returns the arrow's middle and direction on screen.
fn pill(
    app: &mut SolveApp,
    ui: &mut egui::Ui,
    proj: &Proj,
    camera_drag: Option<egui::Id>,
    subject: &Subject,
    taken: &mut Vec<Rect>,
) -> Option<(Pos2, egui::Vec2)> {
    let (base, dir) = subject.arrow();
    let drawn = place(proj, base, dir)?;
    let (mid, u) = (drawn.mid, drawn.u);
    let (a, b) = (mid - u * ARROW_PX, mid + u * ARROW_PX);
    let grab = Rect::from_two_pos(a, b).expand(GRAB);
    taken.push(grab);
    let response = crate::motion::handle(ui, grab, egui::Id::unique("sc_selection_handle"), Sense::click_and_drag());
    crate::scenario::publish_handle("selection:arrow", b);
    let t = solidcraft_theme::Tokens::get();
    let ink = if response.hovered() || dragging(app) { t.accent } else { t.manipulator };
    if let Some(viewport) = camera_drag {
        if response.dragged_by(egui::PointerButton::Primary) {
            ui.ctx().set_dragged_id(viewport);
        }
    } else {
        let response = response.on_hover_cursor(egui::CursorIcon::Grab);
        if response.drag_started_by(egui::PointerButton::Primary)
            && let Some(at) = response.interact_pointer_pos()
        {
            let grab_at = match dir {
                Some(d) if !drawn.face_on => crate::canvas::along(proj, at, base, d),
                _ => Some(0.0),
            };
            app.viewport.selection_handles.drag = grab_at.map(|grab| Drag { grab, press: at, mm_per_px: drawn.mm_per_px, face_on: drawn.face_on });
        }
        // The release frame carries the last move too: it counts, or a quick drag stops short.
        if (response.dragged_by(egui::PointerButton::Primary) || response.drag_stopped_by(egui::PointerButton::Primary))
            && let Some(drag) = app.viewport.selection_handles.drag.clone()
            && let Some(p) = response.interact_pointer_pos()
        {
            let travel = match dir {
                Some(d) if !drag.face_on => crate::canvas::along(proj, p, base, d).map_or(0.0, |v| v - drag.grab),
                Some(_) => f64::from(-(p - drag.press).y) * drag.mm_per_px,
                None => f64::from((p - drag.press).x) * drag.mm_per_px,
            };
            let v = dragged(app, subject, travel);
            let text = editable(app, v);
            app.viewport.selection_handles.pending = Some(Pending { subject: subject.clone(), text, focus: None });
        }
        if response.drag_stopped() || (dragging(app) && !ui.input(|i| i.pointer.primary_down())) {
            // Letting go keeps the value to type over: Enter or a click away applies, Esc drops.
            app.viewport.selection_handles.drag = None;
            if let Some(p) = app.viewport.selection_handles.pending.as_mut() {
                p.focus = Some(true);
            }
        }
    }
    let painter = ui.painter().clone();
    let side = vec2(-u.y, u.x) * 7.0;
    let head = |at: Pos2, way: egui::Vec2| {
        egui::Shape::convex_polygon(vec![at, at - way * 13.0 + side, at - way * 13.0 - side], ink, Stroke::new(1.0, t.overlay))
    };
    painter.line_segment([a + u * 10.0, b - u * 10.0], Stroke::new(LINE + 2.0, t.overlay));
    painter.line_segment([a + u * 10.0, b - u * 10.0], Stroke::new(LINE, ink));
    painter.add(head(b, u));
    painter.add(head(a, -u));
    if let Some(p) = app.viewport.selection_handles.pending.as_ref() {
        moved_outline(app, &painter, proj, subject, &p.text);
    }

    // The pill beside the arrow, and the chip saying what its value is after it.
    let font = egui::FontId::proportional(t.font_body);
    let pending = app.viewport.selection_handles.pending.clone();
    let text = label(app, subject, pending.as_ref().map(|p| p.text.as_str()));
    let galley = painter.layout_no_wrap(text, font.clone(), t.text);
    let width = (galley.size().x + 20.0).max(64.0);
    // Beside the arrow: to its right when it stands up, above it when it lies across.
    let corner = if u.x.abs() > 0.7 { mid + vec2(-width / 2.0, -(GRAB + 8.0 + CHIP_H)) } else { mid + vec2(GRAB + 8.0, -CHIP_H / 2.0) };
    let rect = Rect::from_min_size(corner, vec2(width, CHIP_H));
    taken.push(rect);
    crate::scenario::publish_handle("selection:value", rect.center());
    let value_id = egui::Id::unique(VALUE_ID);
    match pending.filter(|p| p.focus.is_some() || ui.memory(|m| m.has_focus(value_id))) {
        Some(p) => value_box(app, ui, rect, subject, p),
        None => {
            painter.rect(rect, CHIP_H / 2.0, t.overlay, Stroke::new(if editing(app) { 2.5 } else { 1.5 }, t.accent), egui::StrokeKind::Inside);
            painter.galley(rect.center() - galley.size() / 2.0, galley, t.text);
            let click = crate::motion::handle(ui, rect, egui::Id::unique("sc_selection_pill"), Sense::click());
            let typed = if editing(app) || dragging(app) { None } else { typed_start(ui) };
            if click.clicked() || typed.is_some() {
                let text = match &typed {
                    Some(t) => t.clone(),
                    None => app.viewport.selection_handles.pending.as_ref().map_or_else(|| current(app, subject), |p| p.text.clone()),
                };
                // A click selects the value to type over; a digit typed starts it.
                let focus = Some(typed.is_none());
                app.viewport.selection_handles.pending = Some(Pending { subject: subject.clone(), text, focus });
            }
        }
    }
    mode_chip(app, ui, rect, subject, taken);
    Some((mid, u))
}

/// The pill as a text box while the value is typed: Enter applies, Esc drops.
fn value_box(app: &mut SolveApp, ui: &mut egui::Ui, rect: Rect, subject: &Subject, p: Pending) {
    let t = solidcraft_theme::Tokens::get();
    let id = egui::Id::unique(VALUE_ID);
    let mut text = p.text.clone();
    let out = ui.put(rect, egui::TextEdit::singleline(&mut text).id(id).font(egui::FontId::proportional(t.font_body)).margin(vec2(8.0, 5.0)));
    if let Some(select_all) = p.focus {
        out.request_focus();
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
        let end = egui::text::CCursor::new(text.chars().count());
        let from = if select_all { egui::text::CCursor::new(0) } else { end };
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(from, end)));
        state.store(ui.ctx(), id);
    }
    let (enter, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
    if escape {
        app.viewport.selection_handles.pending = None;
        out.surrender_focus();
    } else if enter {
        app.viewport.selection_handles.pending = None;
        out.surrender_focus();
        apply(app, subject, &text);
    } else {
        app.viewport.selection_handles.pending = Some(Pending { subject: subject.clone(), text, focus: None });
    }
}

/// A digit, point or minus typed with nothing else taking the keyboard: the value's first key.
fn typed_start(ui: &egui::Ui) -> Option<String> {
    if ui.ctx().egui_wants_keyboard_input() {
        return None;
    }
    ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Text(t) if t.starts_with(|c: char| c.is_ascii_digit() || c == '.' || c == '-') => Some(t.clone()),
            _ => None,
        })
    })
}

/// The chip after the pill that says what the value is: a wall's total or how far the face
/// moves, a round's radius or a bevel's distance. A click switches it where both can be.
fn mode_chip(app: &mut SolveApp, ui: &mut egui::Ui, pill: Rect, subject: &Subject, taken: &mut Vec<Rect>) {
    let state = &app.viewport.selection_handles;
    let (text, switch) = match subject {
        Subject::Face { thickness, .. } => {
            (if state.offset_mode || thickness.is_none() { tr!("ui.direct_offset") } else { tr!("ui.direct_total") }, thickness.is_some())
        }
        Subject::Blend { chamfer, .. } => (if *chamfer { tr!("ui.direct_chamfer") } else { tr!("ui.direct_radius") }, false),
        Subject::Edges { .. } => (if state.chamfer_mode { tr!("ui.direct_chamfer") } else { tr!("ui.direct_radius") }, true),
    };
    let t = solidcraft_theme::Tokens::get();
    let painter = ui.painter().clone();
    let shown = if switch { format!("{text} \u{2228}") } else { text.to_string() };
    let galley = painter.layout_no_wrap(shown, egui::FontId::proportional(t.font_body), if switch { t.text } else { t.text_dim });
    let rect = Rect::from_min_size(pill.right_top() + vec2(6.0, 0.0), vec2(galley.size().x + 18.0, CHIP_H));
    taken.push(rect);
    crate::scenario::publish_handle("selection:mode", rect.center());
    let response = crate::motion::handle(ui, rect, egui::Id::unique("sc_selection_mode"), Sense::click());
    let fill = if response.hovered() && switch { t.accent.gamma_multiply(0.25) } else { t.overlay };
    painter.rect(rect, CHIP_H / 2.0, fill, Stroke::new(1.0, t.text_dim.gamma_multiply(0.6)), egui::StrokeKind::Inside);
    painter.galley(rect.center() - galley.size() / 2.0, galley, t.text);
    if switch && response.clicked() {
        let state = &mut app.viewport.selection_handles;
        match subject {
            Subject::Face { .. } => {
                state.offset_mode = !state.offset_mode;
                // What was typed meant the other thing: start again from the value now.
                state.pending = None;
            }
            _ => state.chamfer_mode = !state.chamfer_mode,
        }
    }
}

/// While a face's new place is pending: its edges drawn where it will be.
fn moved_outline(app: &SolveApp, painter: &egui::Painter, proj: &Proj, subject: &Subject, text: &str) {
    let Subject::Face { body, face, normal, thickness, .. } = subject else { return };
    let Ok(v) = crate::length_input::eval(&app.session.doc, text, ValueKind::Length) else { return };
    let shift = *normal * face_move(app, *thickness, v);
    let st = crate::open_meshing::session_world(&app.session);
    let Some(b) = st.body(body) else { return };
    let m = b.mesh();
    let Ok(face) = u32::try_from(*face) else { return };
    let t = solidcraft_theme::Tokens::get();
    for e in m.face_edges(face) {
        let Some(pts) = m.edges.get(e) else { continue };
        let screen: Vec<Pos2> = pts.iter().filter_map(|p| proj.to_screen(*p + shift)).collect();
        if screen.len() >= 2 {
            painter.add(egui::Shape::line(screen, Stroke::new(2.0, t.accent)));
        }
    }
}

/// The tools the column on the left lists for the selection: every one that fits it, the
/// creating and sketching tools with nothing selected. Measure is always last.
pub(crate) fn column_entries(app: &SolveApp) -> Vec<&'static str> {
    let sel = &app.session.selection;
    let all = |f: fn(&Sel) -> bool| !sel.is_empty() && sel.iter().all(f);
    let mut v: Vec<&'static str> = if sel.is_empty() {
        vec![
            "sketch.create",
            "sketch.line",
            "sketch.rectangle.two_point",
            "sketch.circle.center",
            "solid.box",
            "solid.cylinder",
            "solid.sphere",
            "solid.extrude",
            "solid.revolve",
            "solid.hole",
        ]
    } else if all(|s| matches!(s, Sel::Body { .. } | Sel::Occurrence { .. })) {
        vec![
            "solid.move",
            "solid.scale",
            "solid.pattern.rectangular",
            "solid.pattern.circular",
            "solid.pattern.path",
            "solid.align",
            "solid.fillet",
            "solid.chamfer",
            "solid.shell",
            "solid.mirror",
            "solid.combine",
            "solid.split_body",
            "sketch.project",
        ]
    } else if all(|s| matches!(s, Sel::Face { .. })) {
        let mut v = entries(app);
        v.extend(["solid.fillet", "solid.chamfer", "solid.split_face", "sketch.create", "solid.hole"]);
        v
    } else {
        entries(app)
    };
    v.push("inspect.measure");
    v
}

/// The part of the view no panel, ribbon or window covers, a little in from its sides.
fn open_area(app: &SolveApp, proj: &Proj) -> Rect {
    crate::viewport_layout::free_rect(proj.rect, &crate::shell::covered_rects(app)).shrink(10.0)
}

/// A one-line hint at the top middle of the view saying what can be done next.
fn toast(app: &SolveApp, ui: &egui::Ui, proj: &Proj, text: &str) {
    let t = solidcraft_theme::Tokens::get();
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::proportional(t.font_body), t.text);
    let size = galley.size() + vec2(28.0, 12.0);
    let view = open_area(app, proj);
    let rect = egui::Align2::CENTER_TOP.anchor_size(view.center_top() + vec2(0.0, 8.0), size);
    painter.rect(rect, size.y / 2.0, t.overlay, Stroke::new(1.0, t.text_dim.gamma_multiply(0.5)), egui::StrokeKind::Outside);
    painter.galley(rect.center() - galley.size() / 2.0, galley, t.text);
    crate::scenario::publish_handle("selection:hint", rect.center());
}

/// The column of tools that fit the selection, docked on the left of the view: an icon, the
/// tool's name and its shortcut a row. A click starts the tool on the selection.
fn column(app: &mut SolveApp, ui: &mut egui::Ui, proj: &Proj) -> Option<Rect> {
    let ids = column_entries(app);
    let t = solidcraft_theme::Tokens::get();
    let font = egui::FontId::proportional(t.font_body);
    let small = egui::FontId::proportional(t.font_body * 0.85);
    let painter = ui.painter().clone();
    struct Row {
        id: &'static str,
        label: std::sync::Arc<egui::Galley>,
        keys: Option<std::sync::Arc<egui::Galley>>,
        icon: &'static str,
        enabled: bool,
    }
    let rows: Vec<Row> = ids
        .into_iter()
        .filter_map(|id| {
            let info = solidcraft_engine::find_command(id)?.info(&app.session);
            let label = app.tr_command(id, info.label).to_owned();
            let ink = if info.enabled { t.text } else { t.text_dim };
            let keys = crate::keymap::display_for(app, id).filter(|k| !k.is_empty()).map(|k| painter.layout_no_wrap(k, small.clone(), t.text_dim));
            Some(Row { id, label: painter.layout_no_wrap(label, font.clone(), ink), keys, icon: info.icon, enabled: info.enabled })
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    let icon = 20.0;
    let pad = 8.0;
    let row_h = CHIP_H + 4.0;
    let label_w = rows.iter().map(|r| r.label.size().x).fold(0.0, f32::max);
    let keys_w = rows.iter().filter_map(|r| r.keys.as_ref().map(|k| k.size().x)).fold(0.0, f32::max);
    let width = pad + icon + 8.0 + label_w + if keys_w > 0.0 { 12.0 + keys_w } else { 0.0 } + pad;
    let height = row_h * rows.len() as f32;
    let view = open_area(app, proj);
    let top = (view.center().y - height / 2.0).max(view.top() + 40.0);
    let rect = Rect::from_min_size(egui::pos2(view.left(), top), vec2(width, height));
    painter.rect(rect.expand(4.0), 8.0, t.overlay, Stroke::new(1.0, t.text_dim.gamma_multiply(0.5)), egui::StrokeKind::Outside);
    for (n, row) in rows.into_iter().enumerate() {
        let r = Rect::from_min_size(rect.left_top() + vec2(0.0, row_h * n as f32), vec2(width, row_h));
        let response = crate::motion::handle(ui, r, egui::Id::unique(("sc_tool_column", row.id)), Sense::click());
        crate::scenario::publish_handle(&format!("menu:{}", row.id), r.center());
        if response.hovered() && row.enabled {
            painter.rect_filled(r.shrink(1.0), 6.0, t.accent.gamma_multiply(0.25));
        }
        let icon_rect = egui::Align2::LEFT_CENTER.anchor_size(r.left_center() + vec2(pad, 0.0), vec2(icon, icon));
        crate::icons::paint_icon(&painter, icon_rect, row.icon, if row.enabled { 1.0 } else { 0.4 });
        painter.galley(egui::Align2::LEFT_CENTER.anchor_size(icon_rect.right_center() + vec2(8.0, 0.0), row.label.size()).min, row.label, t.text);
        if let Some(keys) = row.keys {
            painter.galley(egui::Align2::RIGHT_CENTER.anchor_size(r.right_center() - vec2(pad, 0.0), keys.size()).min, keys, t.text_dim);
        }
        if response.clicked() && row.enabled {
            start(app, row.id);
        }
    }
    Some(rect.expand(4.0))
}

#[cfg(test)]
mod tests {
    use crate::scenario::Harness;
    use serde_json::json;
    use solidcraft_engine::doc::FeatureKind;
    use solidcraft_engine::geom::prelude::*;

    fn open(h: &mut Harness) {
        h.app.home.open = false;
        h.app.preferences.direct_interaction = true;
    }

    fn view(h: &mut Harness) {
        h.step(&json!({"call":"ui.view","params":{"view":"home"}})).unwrap();
        h.step(&json!({"call":"ui.view","params":{"view":"fit"}})).unwrap();
        h.settle();
    }

    /// A 20 x 20 x 10 box shelled 2 thick, open at the top: its floor is 2 thick.
    fn tray() -> Harness {
        let mut h = Harness::new();
        open(&mut h);
        h.app.run("solid.box", json!({"length":20,"width":20,"height":10,"corner":[0,0,0]})).unwrap();
        h.app.run("solid.shell", json!({"faces":[[10,10,10]],"thickness":2})).unwrap();
        // From above: the walls hide the floor from the home view.
        h.step(&json!({"call":"ui.view","params":{"view":"top"}})).unwrap();
        h.step(&json!({"call":"ui.view","params":{"view":"fit"}})).unwrap();
        h.settle();
        h
    }

    /// The height of the tray's floor top: the lowest upward flat face above the underside.
    fn floor(h: &Harness) -> f64 {
        let st = h.app.session.world_state().unwrap();
        let b = st.bodies.first().unwrap();
        (0..b.body.face_count())
            .filter_map(|f| b.body.planar_face(f))
            .filter(|p| p.normal().z > 0.99 && p.origin.z > 1e-6)
            .map(|p| p.origin.z)
            .fold(f64::MAX, f64::min)
    }

    fn pill_text(h: &Harness) -> String {
        match &h.app.viewport.selection_handles.pending {
            Some(p) => p.text.clone(),
            None => super::subject(&h.app).map(|s| super::current(&h.app, &s)).unwrap_or_default(),
        }
    }

    fn empty_spot(h: &Harness) -> [f64; 2] {
        let r = h.app.viewport.rect.unwrap_or(egui::Rect::NOTHING);
        [f64::from(r.left()) + 20.0, f64::from(r.top()) + 20.0]
    }

    #[test]
    fn a_picked_floor_shows_its_thickness_and_a_new_total_moves_it_in_one_undo_step() {
        let mut h = tray();
        h.step(&json!({"click":{"world":[10,10,2]}})).unwrap();
        h.frames(2);
        assert!(
            matches!(super::subject(&h.app), Some(super::Subject::Face { thickness: Some(t), .. }) if (t - 2.0).abs() < 1e-9),
            "{:?}",
            super::subject(&h.app)
        );
        assert_eq!(pill_text(&h), "2", "the floor is 2 thick");
        assert!(h.at(&json!({"handle":"selection:value"})).is_ok(), "the pill shows");
        let features = h.app.session.doc.features.len();
        h.step(&json!({"text":"5"})).unwrap();
        h.frames(2);
        assert_eq!(pill_text(&h), "5", "the digit typed starts the value");
        h.step(&json!({"key":"Enter"})).unwrap();
        h.settle();
        assert_eq!(h.app.session.doc.features.len(), features + 1, "one feature");
        assert!(matches!(h.app.session.doc.features.last().map(|f| &f.kind), Some(FeatureKind::OffsetFace { .. })));
        assert!((floor(&h) - 5.0).abs() < 1e-6, "the floor is 5 thick: {}", floor(&h));
        h.app.run("edit.undo", json!({})).unwrap();
        h.settle();
        assert!((floor(&h) - 2.0).abs() < 1e-6, "one undo puts it back: {}", floor(&h));
    }

    #[test]
    fn offset_mode_moves_the_face_by_the_value_esc_drops_it_and_a_click_away_applies_it() {
        let mut h = tray();
        h.step(&json!({"click":{"world":[10,10,2]}})).unwrap();
        h.frames(2);
        h.step(&json!({"click":{"handle":"selection:mode"}})).unwrap();
        h.frames(2);
        assert!(h.app.viewport.selection_handles.offset_mode);
        assert_eq!(pill_text(&h), "0");
        h.step(&json!({"text":"3"})).unwrap();
        h.frames(2);
        h.step(&json!({"key":"Escape"})).unwrap();
        h.frames(2);
        assert!(h.app.viewport.selection_handles.pending.is_none(), "Esc drops the value");
        assert!((floor(&h) - 2.0).abs() < 1e-6);
        h.step(&json!({"click":{"handle":"selection:value"}})).unwrap();
        h.frames(2);
        h.step(&json!({"text":"1"})).unwrap();
        h.frames(2);
        let spot = empty_spot(&h);
        h.step(&json!({"click": spot})).unwrap();
        h.settle();
        assert!((floor(&h) - 3.0).abs() < 1e-6, "moved up 1: {}", floor(&h));
    }

    #[test]
    fn a_picked_round_shows_its_radius_and_the_value_edits_that_fillet() {
        let mut h = Harness::new();
        open(&mut h);
        h.app.run("solid.box", json!({"length":20,"width":20,"height":10,"corner":[0,0,0]})).unwrap();
        h.app.run("solid.fillet", json!({"edges":[[10,0,10]],"radius":2})).unwrap();
        view(&mut h);
        let features = h.app.session.doc.features.len();
        // A point on the round, half way round it.
        let c = 2.0 - 2.0 * std::f64::consts::FRAC_1_SQRT_2;
        h.step(&json!({"click":{"world":[10, c, 10.0 - c]}})).unwrap();
        h.frames(2);
        let subject = super::subject(&h.app);
        assert!(matches!(subject, Some(super::Subject::Blend { chamfer: false, .. })), "{:?}", h.app.session.selection);
        assert_eq!(pill_text(&h), "2");
        assert!(subject.is_some_and(|s| super::label(&h.app, &s, None).starts_with('R')));
        h.step(&json!({"text":"3"})).unwrap();
        h.frames(2);
        h.step(&json!({"key":"Enter"})).unwrap();
        h.settle();
        assert_eq!(h.app.session.doc.features.len(), features, "the fillet was edited, nothing added");
        match h.app.session.doc.features.last().map(|f| &f.kind) {
            Some(FeatureKind::Fillet { radius, .. }) => assert!(radius.as_str().starts_with('3'), "{radius:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_edge_arrow_fillets_out_of_the_body_and_chamfers_into_it() {
        for chamfer in [false, true] {
            let mut h = Harness::new();
            open(&mut h);
            h.app.run("solid.box", json!({"length":20,"width":20,"height":10,"corner":[0,0,0]})).unwrap();
            view(&mut h);
            h.step(&json!({"click":{"world":[10,0,10]}})).unwrap();
            h.frames(2);
            assert!(matches!(super::subject(&h.app), Some(super::Subject::Edges { .. })), "an edge is picked");
            let [x, y] = h.at(&json!({"handle":"selection:arrow"})).unwrap();
            let [bx, by] = h.at(&json!({"world":[10,0,10]})).unwrap();
            // The arrow's head points out of the body: that way rounds, the other way bevels.
            let k = if chamfer { -1.5 } else { 1.5 };
            let (ux, uy) = ((x - bx) * k, (y - by) * k);
            h.step(&json!({"drag":[[bx, by],[bx + ux * 0.5, by + uy * 0.5],[bx + ux, by + uy]],"steps":12})).unwrap();
            h.frames(2);
            assert!(h.app.viewport.selection_handles.pending.is_some(), "chamfer {chamfer}: the drag left a value");
            h.step(&json!({"key":"Enter"})).unwrap();
            h.settle();
            match h.app.session.doc.features.last().map(|f| &f.kind) {
                Some(FeatureKind::Fillet { .. }) if !chamfer => {}
                Some(FeatureKind::Chamfer { .. }) if chamfer => {}
                other => panic!("chamfer {chamfer}: last feature {other:?}"),
            }
        }
    }

    #[test]
    fn the_menu_lists_what_fits_the_selection() {
        let mut h = Harness::new();
        open(&mut h);
        h.app.run("solid.box", json!({"length":20,"width":20,"height":10,"corner":[0,0,0]})).unwrap();
        view(&mut h);
        h.step(&json!({"click":{"world":[10,10,10]}})).unwrap();
        h.frames(2);
        assert_eq!(super::entries(&h.app), ["solid.press_pull", "solid.offset_face", "solid.transform_face", "solid.shell"]);
        h.step(&json!({"click":{"world":[10,0,10]}})).unwrap();
        h.frames(2);
        assert_eq!(super::entries(&h.app), ["solid.fillet", "solid.chamfer"]);
        h.step(&json!({"click":{"handle":"menu:solid.chamfer"}})).unwrap();
        h.frames(2);
        assert!(h.app.dialog.is_some(), "the menu starts Chamfer");
    }

    #[test]
    fn the_column_offers_creating_tools_with_nothing_picked_and_body_tools_on_a_body() {
        let mut h = Harness::new();
        open(&mut h);
        h.app.run("solid.box", json!({"length":20,"width":20,"height":10,"corner":[0,0,0]})).unwrap();
        view(&mut h);
        h.app.session.selection.clear();
        h.frames(2);
        let empty = super::column_entries(&h.app);
        assert!(empty.contains(&"sketch.create") && empty.contains(&"solid.box"), "{empty:?}");
        assert!(h.at(&json!({"handle":"menu:sketch.create"})).is_ok(), "the column shows");
        let name = h.app.session.world_state().unwrap().bodies.first().unwrap().name.clone();
        h.app.session.selection = vec![solidcraft_engine::Sel::Body { name }];
        h.frames(2);
        let body = super::column_entries(&h.app);
        assert_eq!(body.first(), Some(&"solid.move"));
        assert_eq!(body.last(), Some(&"inspect.measure"));
        assert!(body.contains(&"solid.combine") && !body.contains(&"sketch.line"), "{body:?}");
        h.step(&json!({"click":{"handle":"menu:solid.move"}})).unwrap();
        h.frames(6);
        assert!(h.app.dialog.is_some(), "a row starts its tool on the body");
    }
}
