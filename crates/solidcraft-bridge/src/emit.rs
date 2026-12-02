//! Part lists → SolidCraft engine commands.

use cabinet_core::PartList;
use cabinet_core::geom::{Aabb, Axis, Vec3};
use cabinet_core::model::BiscuitSize;
use cabinet_core::part::{BorePurpose, Dir, Operation, Part, PartRole};
use cabinet_core::standins::{Shape, StandIn, stand_ins};
use serde_json::{Value, json};

/// How much of the machining to model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    /// Plain panels. Fast; for layout and presentation.
    Design,
    /// Panels with every bore, groove and biscuit slot cut. For checking and export. Slots are
    /// their bounding boxes, which SolidCraft cuts quickly.
    Manufacturing,
    /// As Manufacturing, with each biscuit slot the lens the 100 mm cutter leaves. Its sloping
    /// faces make SolidCraft's later cuts in those panels slow: about 3 × the time (docs/perf.md).
    Exact,
}

fn arr(v: Vec3) -> Value {
    json!([round(v.x), round(v.y), round(v.z)])
}

/// Keeps commands readable and stable across runs: 1/1000 mm is far below machining tolerance.
fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn colour(role: PartRole) -> &'static str {
    match role {
        _ if role.is_front() => "#c9a77c",
        PartRole::ShoeShelf | PartRole::ShoeLip => "#c9a77c",
        PartRole::Back => "#b9b4aa",
        _ => "#ece9e2",
    }
}

/// The commands that build `list` inside a new component named after the cabinet, then return to
/// the root component. `spec` is stored on the component so the cabinet can be edited later.
pub fn emit_cabinet(list: &PartList, detail: Detail, spec: Option<&Value>) -> Vec<Value> {
    emit_cabinet_with(list, detail, spec, &[])
}

/// [`emit_cabinet`], leaving out the stand-ins named in `real`: the hardware the supplier's own
/// models replace ([`hardware_inserts`]).
pub fn emit_cabinet_with(
    list: &PartList,
    detail: Detail,
    spec: Option<&Value>,
    real: &[String],
) -> Vec<Value> {
    let mut cmds = vec![json!({
        "command": "component.create",
        "params": { "name": list.cabinet, "activate": true }
    })];
    for p in &list.parts {
        cmds.push(json!({
            "command": "solid.box",
            "params": {
                "length": round(list.visible_bounds(p).size.x),
                "width": round(list.visible_bounds(p).size.y),
                "height": round(list.visible_bounds(p).size.z),
                "corner": arr(list.visible_bounds(p).min),
                "operation": "new",
                "body_name": p.name,
                "name": p.name,
            }
        }));
    }
    // Rounded corners and arches are part of the shape: every detail level has them, before
    // any cut.
    for op in &list.operations {
        match op {
            Operation::EdgeFinish { part, edges, size, bevel } => cmds.push(if *bevel {
                json!({"command": "solid.chamfer", "params": {"body": part,
                    "edges": edges.iter().copied().map(arr).collect::<Vec<_>>(), "distance": round(*size)}})
            } else {
                json!({"command": "solid.fillet", "params": {"body": part,
                    "edges": edges.iter().copied().map(arr).collect::<Vec<_>>(), "radius": round(*size)}})
            }),
            Operation::Round { part, at, radius } => cmds.push(json!({
                "command": "solid.fillet",
                "params": { "body": part, "edges": [arr(*at)], "radius": round(*radius) }
            })),
            Operation::Arch {
                part,
                centre,
                radius,
            } => {
                if let Some(p) = list.part(part) {
                    cmds.extend(arch_cut(p, *centre, *radius));
                }
            }
            // A sharknose: the edge bevelled, its legs the box's sizes along the edge's two faces
            // (the horizontal face first: SolidCraft takes the face facing up most first).
            Operation::Chamfer { part, at, bounds } => {
                let p = list.part(part);
                if p.is_some_and(|p| p.role == PartRole::Benchtop) {
                    cmds.extend(mitre_cut(part, *at, *bounds, cmds.len()));
                    continue;
                }
                let (along_t, along_z) = p
                    .map(|p| (bounds.size.get(p.thickness_axis), bounds.size.z))
                    .unwrap_or((bounds.size.y, bounds.size.z));
                let top = p.is_none_or(|p| (at.z - p.bounds.max().z).abs() < 1e-6);
                let bottom = p.is_some_and(|p| (at.z - p.bounds.min.z).abs() < 1e-6);
                if !top && !bottom {
                    // Up a door's opening side neither face looks up, so which one SolidCraft takes
                    // first is its own choice (0.45 swapped it, and the 20.8 mm leg ran through an
                    // 18 mm door). The wedge is cut as drawn instead.
                    cmds.extend(mitre_cut(part, *at, *bounds, cmds.len()));
                    continue;
                }
                let (d1, d2) = if top {
                    (along_t, along_z)
                } else {
                    (along_z, along_t)
                };
                cmds.push(json!({
                    "command": "solid.chamfer",
                    "params": { "body": part, "edges": [arr(*at)], "distance": round(d1), "distance2": round(d2) }
                }));
            }
            // A benchtop's sink or cooktop hole, its inside corners filleted when rounded.
            Operation::Cutout {
                part,
                bounds,
                radius,
                ..
            } => {
                // A lower skin may cross only part of an opening. Cut with a rounded tool:
                // filleting the resulting hole would require corners outside the target body.
                if *radius > 0.0 && list.part(part).is_some_and(|p|
                    bounds.min.x < p.bounds.min.x || bounds.max().x > p.bounds.max().x
                    || bounds.min.y < p.bounds.min.y || bounds.max().y > p.bounds.max().y) {
                    cmds.extend(rounded_cutout(part, *bounds, *radius, cmds.len()));
                    continue;
                }
                cmds.push(cut_box(bounds.min, bounds.size, std::slice::from_ref(part)));
                if *radius > 0.0 {
                    let (lo, hi) = (bounds.min, bounds.max());
                    let z = lo.z + bounds.size.z / 2.0;
                    let edges: Vec<Value> =
                        [(lo.x, lo.y), (hi.x, lo.y), (hi.x, hi.y), (lo.x, hi.y)]
                            .iter()
                            .map(|&(x, y)| arr(Vec3::new(x, y, z)))
                            .collect();
                    cmds.push(json!({
                        "command": "solid.fillet",
                        "params": { "body": part, "edges": edges, "radius": round(*radius) }
                    }));
                }
            }
            _ => {}
        }
    }
    if detail != Detail::Design {
        // Before the grooves: the rail's own groove runs on through its tenons.
        for p in &list.parts {
            for t in list.rail_tenons(p) {
                cmds.push(json!({
                    "command": "solid.box",
                    "params": {
                        "length": round(t.size.x),
                        "width": round(t.size.y),
                        "height": round(t.size.z),
                        "corner": arr(t.min),
                        "operation": "join",
                        "targets": [p.name],
                    }
                }));
            }
        }
        for op in &list.operations {
            match op {
                Operation::Groove { part, bounds } | Operation::Mortise { part, bounds, .. } => {
                    cmds.push(cut_box(bounds.min, bounds.size, std::slice::from_ref(part)))
                }
                Operation::BiscuitSlot { parts, bounds, .. } if detail == Detail::Manufacturing => {
                    cmds.push(cut_box(bounds.min, bounds.size, parts.as_slice()))
                }
                _ => {}
            }
        }
        if detail == Detail::Exact {
            cmds.extend(slot_batches(&list.cabinet, &list.operations));
        }
        cmds.extend(bore_batches(&list.operations));
    } else {
        // These rebates are visible clearances for stone, rather than hidden machining.
        for op in &list.operations {
            if let Operation::Groove { part, bounds } = op
                && list.part(part).is_some_and(|p| {
                    matches!(p.role, PartRole::BenchtopSupport | PartRole::EdgeBand)
                })
            {
                cmds.push(cut_box(bounds.min, bounds.size, std::slice::from_ref(part)));
            }
        }
        // Visible through-holes belong to the shape, including the Design export Blender uses.
        // A leg's plate is drawn at every level too, so its tips still need their holes.
        let plates: Vec<Operation> = list
            .operations
            .iter()
            .filter(|o| {
                matches!(
                    o,
                    Operation::Bore {
                        purpose: cabinet_core::part::BorePurpose::LegPlate
                            | cabinet_core::part::BorePurpose::TapHole,
                        ..
                    }
                )
            })
            .cloned()
            .collect();
        cmds.extend(bore_batches(&plates));
    }
    // Legs and handles at every detail level, so a cabinet never floats and shows how it opens;
    // hinge and runner stand-ins only with machining. A stand-in is left out where the supplier's own model is put in (`real`).
    let (biscuits, hardware) = {
        let biscuits = if detail == Detail::Design {
            Vec::new()
        } else {
            biscuit_bodies(&list.cabinet, &list.operations, &mut cmds)
        };
        let hardware: Vec<StandIn> = stand_ins(list)
            .into_iter()
            .filter(|s| {
                detail != Detail::Design
                    || s.name.contains(".Leg")
                    || s.item.starts_with("handle.")
                    || opening_hardware(&s.item)
            })
            .filter(|s| !real.contains(&s.name))
            .collect();
        cmds.extend(hardware.iter().flat_map(stand_in));
        (biscuits, hardware)
    };
    // A board at an angle is cut flat, so it turns last. `solid.move` turns about a line through
    // the origin: over there, round, and back.
    for (name, tilt) in &list.tilts {
        let to_origin = [0.0, -tilt.pivot_y, -tilt.pivot_z];
        let back = [0.0, tilt.pivot_y, tilt.pivot_z];
        cmds.push(json!({
            "command": "solid.move",
            "params": { "bodies": [name], "translate": to_origin }
        }));
        cmds.push(json!({
            "command": "solid.move",
            "params": { "bodies": [name], "axis": [1.0, 0.0, 0.0], "angle": format!("{} deg", tilt.degrees) }
        }));
        cmds.push(json!({
            "command": "solid.move",
            "params": { "bodies": [name], "translate": back }
        }));
    }
    // One appearance command per colour keeps the batch short.
    let mut by_colour: Vec<(&str, Vec<&str>)> = Vec::new();
    for p in &list.parts {
        let c = colour(p.role);
        match by_colour.iter_mut().find(|(k, _)| *k == c) {
            Some((_, v)) => v.push(&p.name),
            None => by_colour.push((c, vec![&p.name])),
        }
    }
    if !biscuits.is_empty() {
        by_colour.push((
            BISCUIT_COLOUR,
            biscuits.iter().map(String::as_str).collect(),
        ));
    }
    if !hardware.is_empty() {
        by_colour.push((
            HARDWARE_COLOUR,
            hardware.iter().map(|h| h.name.as_str()).collect(),
        ));
    }
    for (c, bodies) in by_colour {
        cmds.push(
            json!({ "command": "appearance.assign", "params": { "bodies": bodies, "color": c } }),
        );
    }
    for field in &list.tile_fields {
        emit_tiles(field, &mut cmds);
    }
    if let Some(spec) = spec {
        cmds.push(json!({
            "command": "component.metadata.set",
            "params": {
                "component": list.cabinet,
                "description": "Cabinet generated by CabinetForSolidcraft",
                "values": { crate::METADATA_KEY: spec }
            }
        }));
    }
    cmds.push(json!({ "command": "component.activate", "params": { "component": "root" } }));
    cmds
}

/// An earlier build of a cabinet found in the design, read from `component.list`.
#[derive(Clone, Debug, PartialEq)]
pub struct Existing {
    /// Where the user moved it: a row-major 3 × 4 rigid transform, or `None` where it was built.
    pub moved: Option<[f64; 12]>,
}

/// Finds the cabinet's component in a `component.list` result. With several placements (the user
/// copied it), the first one is kept.
pub fn find_existing(listing: &Value, cabinet: &str) -> Option<Existing> {
    let component = listing["components"]
        .as_array()?
        .iter()
        .find(|c| c["name"] == cabinet)?;
    let moved = component["occurrences"]
        .as_array()
        .and_then(|o| o.first())
        .and_then(|o| row_major(&o["transform"]))
        .filter(|m| *m != IDENTITY);
    Some(Existing { moved })
}

const IDENTITY: [f64; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];

/// SolidCraft lists a transform as four columns (the last one the translation, then 1);
/// `occurrence.move` takes rows. Rounded like every coordinate we send.
fn row_major(columns: &Value) -> Option<[f64; 12]> {
    let c: Vec<Vec<f64>> = serde_json::from_value(columns.clone()).ok()?;
    if c.len() != 4 || c.iter().any(|col| col.len() < 3) {
        return None;
    }
    let mut m = [0.0; 12];
    for row in 0..3 {
        for col in 0..4 {
            m[row * 4 + col] = round(c[col][row]);
        }
    }
    Some(m)
}

/// [`emit_cabinet`] as one all-or-nothing batch that replaces an earlier build: it deletes the old
/// component first and puts the new one where the user had moved the old one.
pub fn replace_cabinet(
    list: &PartList,
    detail: Detail,
    spec: Option<&Value>,
    existing: Option<&Existing>,
    real: &[String],
) -> Vec<Value> {
    let mut cmds = Vec::new();
    if existing.is_some() {
        cmds.push(
            json!({ "command": "component.delete", "params": { "component": list.cabinet } }),
        );
    }
    cmds.extend(emit_cabinet_with(list, detail, spec, real));
    if let Some(m) = existing.and_then(|e| e.moved) {
        // SolidCraft 0.22 grounds the first part of a design when it is made, and a grounded
        // placement refuses to move. Unground it explicitly (0.20 accepts this too).
        cmds.push(json!({
            "command": "occurrence.ground",
            "params": { "occurrence": format!("{}:1", list.cabinet), "grounded": false }
        }));
        // A new component's only placement is `<name>:1`, at identity, so this rigid move puts it
        // where the old one was.
        cmds.push(json!({
            "command": "occurrence.move",
            "params": { "occurrence": format!("{}:1", list.cabinet), "space": "world", "matrix": m }
        }));
    }
    cmds
}

/// Painted boards' look in SolidCraft: its colour and how shiny the finish is. By board id, as
/// (`#rrggbb`, roughness).
pub fn board_paints(
    list: &PartList,
    paints: &std::collections::BTreeMap<String, (String, f64)>,
) -> Vec<Value> {
    let painted: Vec<Value> = list
        .parts
        .iter()
        .filter_map(|p| {
            let (colour, roughness) = paints.get(&p.board)?;
            Some(json!({
                "command": "appearance.assign",
                "params": {
                    "bodies": [p.name],
                    "color": colour,
                    "pbr": { "metallic": 0.0, "roughness": roughness, "dielectric_ior": 1.5 },
                }
            }))
        })
        .collect();
    if painted.is_empty() {
        return Vec::new();
    }
    let mut cmds =
        vec![json!({ "command": "component.activate", "params": { "component": list.cabinet } })];
    cmds.extend(painted);
    cmds.push(json!({ "command": "component.activate", "params": { "component": "root" } }));
    cmds
}

/// One repeat of a lining board's routed face.
#[derive(Clone, Debug, PartialEq)]
pub struct LiningSection {
    pub module: f64,
    /// [across, depth below the face], from 0 to `module`.
    pub points: Vec<[f64; 2]>,
}

/// Which side of a lining board faces the room, as the sign along its thickness axis. Fronts look
/// forward. A named side looks away from its cabinet; anything else, away from the run's middle.
fn room_side(p: &Part, run_centre: f64) -> f64 {
    if p.thickness_axis == Axis::Y {
        return if p.name.contains("Back") { 1.0 } else { -1.0 };
    }
    if p.name.ends_with("Left") {
        -1.0
    } else if p.name.ends_with("Right") {
        1.0
    } else if p.bounds.center().get(p.thickness_axis) < run_centre {
        -1.0
    } else {
        1.0
    }
}

/// The grooves across a board `width` wide: each a closed outline in (across, depth), running above
/// the face so the cut is clean there. The pattern repeats from one edge; the last is cut short.
fn groove_outlines(section: &LiningSection, width: f64) -> Vec<Vec<[f64; 2]>> {
    let mut outlines = Vec::new();
    let mut run: Vec<[f64; 2]> = Vec::new();
    let mut close = |run: &mut Vec<[f64; 2]>| {
        if run.len() > 1 && run.iter().any(|p| p[1] > 0.01) {
            let (first, last) = (run[0][0], run[run.len() - 1][0]);
            if last - first > 0.01 {
                let mut outline = run.clone();
                outline.push([last, -1.0]);
                outline.push([first, -1.0]);
                outlines.push(outline);
            }
        }
        run.clear();
    };
    let mut start = 0.0;
    while start < width - 1e-6 {
        for pair in section.points.windows(2) {
            let (a, b) = (
                [pair[0][0] + start, pair[0][1]],
                [pair[1][0] + start, pair[1][1]],
            );
            if a[0] >= width {
                break;
            }
            // Along the face itself: between grooves.
            if a[1] <= 0.01 && b[1] <= 0.01 {
                close(&mut run);
                continue;
            }
            if run.is_empty() {
                run.push(a);
            }
            if b[0] > width {
                let t = (width - a[0]) / (b[0] - a[0]);
                run.push([width, a[1] + (b[1] - a[1]) * t]);
                break;
            }
            run.push(b);
        }
        start += section.module;
    }
    close(&mut run);
    outlines
}

/// Cuts a lining board's routed profile into its room side, along its length. All its grooves in one
/// sketch, as every cut costs more the more features a body has (docs/perf.md).
pub fn lining_cut(p: &Part, section: &LiningSection, run_centre: f64) -> Vec<Value> {
    let t = p.thickness_axis;
    let across = if t == Axis::X { Axis::Y } else { Axis::X };
    let b = p.bounds;
    let side = room_side(p, run_centre);
    let face = if side < 0.0 {
        b.min.get(t)
    } else {
        b.max().get(t)
    };
    let to_sketch = |[a, depth]: [f64; 2]| {
        let w = Vec3::default()
            .with(across, b.min.get(across) + a)
            .with(t, face - side * depth);
        json!([round(w.x), round(w.y)])
    };
    let sketch = format!("{}.Profile", p.name);
    let mut cmds = vec![json!({
        "command": "sketch.create",
        "params": {
            "plane": {
                "origin": arr(Vec3::new(0.0, 0.0, b.min.z)),
                "x_dir": [1.0, 0.0, 0.0],
                "y_dir": [0.0, 1.0, 0.0],
            },
            "name": sketch,
        }
    })];
    let outlines = groove_outlines(section, b.size.get(across));
    if outlines.is_empty() {
        return Vec::new();
    }
    for outline in outlines {
        // The engine refuses a zero-length line: a section's near-repeats can round to one.
        let mut points: Vec<Value> = outline.into_iter().map(to_sketch).collect();
        points.dedup();
        if points.len() > 1 && points.first() == points.last() {
            points.pop();
        }
        cmds.push(json!({
            "command": "sketch.line",
            "params": { "points": points, "closed": true }
        }));
    }
    cmds.push(json!({ "command": "sketch.finish", "params": {} }));
    cmds.push(json!({
        "command": "solid.extrude",
        "params": {
            "sketch": sketch,
            "profiles": "all",
            "distance": round(b.size.z),
            "direction": "positive",
            "operation": "cut",
            "targets": [p.name],
            "name": format!("{}.Routing", p.name),
        }
    }));
    cmds
}

/// Every lining board's routed profile in a cabinet, by board id.
pub fn lining_cuts(
    list: &PartList,
    sections: &std::collections::BTreeMap<String, LiningSection>,
    run_centre: f64,
) -> Vec<Value> {
    list.parts
        .iter()
        .filter_map(|p| sections.get(&p.board).map(|s| lining_cut(p, s, run_centre)))
        .flatten()
        .collect()
}

/// The boards' own colours on a built cabinet, where the catalog has them: `colours` maps a board
/// id to `#RRGGBB`. A framed door's panel with no board of its own takes its frame's.
pub fn board_colours(
    list: &PartList,
    colours: &std::collections::BTreeMap<String, String>,
) -> Vec<Value> {
    let mut by_colour = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    let frame = list
        .by_role(PartRole::FrameStile)
        .next()
        .map(|p| p.board.as_str());
    for p in &list.parts {
        let board = if p.board.is_empty() && p.role == PartRole::FramePanel {
            frame.unwrap_or_default()
        } else {
            p.board.as_str()
        };
        let tape_colour = board
            .strip_prefix("edgeband:")
            .and_then(|s| s.split(':').next());
        if let Some(colour) = colours.get(board).map(String::as_str).or(tape_colour) {
            by_colour.entry(colour).or_default().push(&p.name);
        }
    }
    if by_colour.is_empty() {
        return Vec::new();
    }
    let mut cmds =
        vec![json!({ "command": "component.activate", "params": { "component": list.cabinet } })];
    for (colour, bodies) in by_colour {
        cmds.push(json!({ "command": "appearance.assign", "params": { "bodies": bodies, "color": colour } }));
    }
    cmds.push(json!({ "command": "component.activate", "params": { "component": "root" } }));
    cmds
}

/// Beyond this a field is one slab in the tile's colour: each tile is a body, and a mosaic has
/// thousands. The viewport draws every joint whatever the count.
const MOST_TILE_BODIES: usize = 1500;
/// The bed behind the tiles, in the grout's colour: it shows through the joints.
const TILE_BED: f64 = 2.0;

/// A splashback: a bed in the grout's colour on the wall, with each tile on it, so the joints are
/// real gaps between bodies.
fn emit_tiles(field: &cabinet_core::tiling::TileField, cmds: &mut Vec<Value>) {
    let b = field.bounds;
    let tiles = field.spec.layout(b.size.x, b.size.z);
    let slab = |name: String, min: Vec3, size: Vec3| {
        json!({
            "command": "solid.box",
            "params": {
                "length": round(size.x),
                "width": round(size.y),
                "height": round(size.z),
                "corner": arr(min),
                "operation": "new",
                "body_name": name,
                "name": name,
            }
        })
    };
    let assign = |bodies: Vec<String>, colour: &str| json!({ "command": "appearance.assign", "params": { "bodies": bodies, "color": colour } });
    if field.spec.is_sheet() || tiles.len() > MOST_TILE_BODIES {
        cmds.push(slab(field.name.clone(), b.min, b.size));
        cmds.push(assign(vec![field.name.clone()], &field.spec.colour));
        return;
    }
    let bed = TILE_BED.min(b.size.y / 2.0);
    let face = b.size.y - bed;
    let bed_name = format!("{}.Bed", field.name);
    cmds.push(slab(
        bed_name.clone(),
        Vec3::new(b.min.x, b.min.y + face, b.min.z),
        Vec3::new(b.size.x, bed, b.size.z),
    ));
    cmds.push(assign(vec![bed_name], &field.spec.grout_colour));
    let mut names = Vec::with_capacity(tiles.len());
    for (n, t) in tiles.iter().enumerate() {
        let name = format!("{}.{}", field.name, n + 1);
        cmds.push(slab(
            name.clone(),
            Vec3::new(b.min.x + t.x, b.min.y, b.min.z + t.z),
            Vec3::new(t.width, face, t.height),
        ));
        names.push(name);
    }
    cmds.push(assign(names, &field.spec.colour));
}

/// The supplier models a build at `detail` puts in. Handles go in at every level, as they are part
/// of how the cabinet looks and have no stand-in; the rest of the hardware is manufacturing
/// detail, and slow to load.
/// How a front opens is a design choice, so Design detail shows it, as it shows handles: a build
/// with SERVO-DRIVE or TIP-ON picked must look different from one without.
fn opening_hardware(item: &str) -> bool {
    item.starts_with("blum.servo-drive.")
        || item.starts_with("blum.aventos.")
        || item.starts_with("blum.tip-on")
        || item.contains("sliding-track")
}

pub fn models_for(
    detail: Detail,
    placements: &[cabinet_core::cad::CadPlacement],
    index: &[crate::vendor::VendorModel],
) -> Vec<crate::vendor::VendorInstance> {
    let wanted: Vec<_> = placements
        .iter()
        .filter(|p| {
            detail != Detail::Design
                || p.item.starts_with("handle.")
                || p.item.starts_with("hafele.loox5.")
                // A sink is part of the look: the render and the design build both show it.
                || p.item.starts_with("sink.")
                || p.item.starts_with("tap.")
                || opening_hardware(&p.item)
        })
        .cloned()
        .collect();
    crate::vendor::resolve(&wanted, index)
}

/// The supplier models for a cabinet, inserted into its component in the cabinet's own frame:
/// one command per model, each loading a file, so they are sent one at a time (a batch refuses
/// file loads) after the cabinet's batch. Each component is named like the stand-in it
/// replaces (`B01.Hinge1`).
pub fn hardware_inserts(cabinet: &str, models: &[crate::vendor::VendorInstance]) -> Vec<Value> {
    if models.is_empty() {
        return Vec::new();
    }
    let mut cmds =
        vec![json!({ "command": "component.activate", "params": { "component": cabinet } })];
    let mut seen = std::collections::BTreeMap::<&str, usize>::new();
    // Each file is read once a cabinet: a model placed again is a copy of the first, which
    // SolidCraft 0.50 does in a moment where an import takes seconds (a cabinet's four legs were
    // most of its build). The copies share the first's definition, so one colour does for all.
    let mut first =
        std::collections::BTreeMap::<&std::path::Path, (String, Vec<f64>, usize)>::new();
    for m in models {
        let matrix: Vec<f64> = m.transform.iter().map(|v| round(*v)).collect();
        if let Some((component, placed, count)) = first.get_mut(m.step.as_path()) {
            *count += 1;
            cmds.push(json!({
                "command": "occurrence.copy",
                "params": { "component": component }
            }));
            // A move composes with the placement the copy starts from: undo that one first.
            let relative: Vec<f64> = compose(&matrix, &invert(placed))
                .iter()
                .map(|v| round(*v))
                .collect();
            cmds.push(json!({
                "command": "occurrence.move",
                "params": { "occurrence": format!("{component}:{count}"), "matrix": relative }
            }));
            continue;
        }
        // A model of several files shares one placement's name, but each mesh needs its own to be
        // moved by: the second would otherwise stay at the origin.
        let n = seen.entry(&m.name).or_default();
        *n += 1;
        let name = if *n == 1 {
            m.name.clone()
        } else {
            format!("{} {n}", m.name)
        };
        let is_mesh = m
            .step
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("stl"));
        if is_mesh {
            // A mesh-native model (the ABI handle import) enters as a mesh body. `file.insert_mesh`
            // takes no matrix and ignores one: it lands at the origin until it is moved.
            cmds.push(json!({
                "command": "file.insert_mesh",
                "params": { "path": m.step, "name": name }
            }));
            cmds.push(json!({
                "command": "occurrence.move",
                "params": { "occurrence": format!("{name}:1"), "matrix": matrix }
            }));
            cmds.extend(finish_colour(m, &name));
        } else {
            cmds.push(json!({
                "command": "file.insert_step",
                "params": { "path": m.step, "name": name, "matrix": matrix }
            }));
        }
        first.insert(m.step.as_path(), (name, matrix, 1));
    }
    cmds.push(json!({ "command": "component.activate", "params": { "component": "root" } }));
    cmds
}

/// A rigid row-major 3 × 4 placement's inverse: the rotation transposed, the translation taken
/// back through it.
fn invert(m: &[f64]) -> Vec<f64> {
    let r = |i: usize, j: usize| m[i * 4 + j];
    let mut out = vec![0.0; 12];
    for i in 0..3 {
        for j in 0..3 {
            out[i * 4 + j] = r(j, i);
        }
        out[i * 4 + 3] = -(0..3).map(|k| r(k, i) * r(k, 3)).sum::<f64>();
    }
    out
}

/// `a` after `b`, both rigid row-major 3 × 4 placements.
fn compose(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = vec![0.0; 12];
    for i in 0..3 {
        for j in 0..4 {
            out[i * 4 + j] = (0..3).map(|k| a[i * 4 + k] * b[k * 4 + j]).sum::<f64>()
                + if j == 3 { a[i * 4 + 3] } else { 0.0 };
        }
    }
    out
}

/// A catalog finish on a model whose file carries no colour: the look the app's view draws.
fn finish_colour(m: &crate::vendor::VendorInstance, name: &str) -> Option<Value> {
    let item = cabinet_core::hardware::item(&m.item).ok()?;
    let rgb = *item.parameters.get("finish_colour_rgb")? as u32;
    let metallic = if item.parameters.contains_key("matte") {
        0.0
    } else {
        1.0
    };
    Some(json!({
        "command": "appearance.assign",
        "params": {
            "components": [name],
            "color": format!("#{rgb:06x}"),
            "pbr": { "metallic": metallic, "roughness": 0.45, "dielectric_ior": 1.5 },
        }
    }))
}

/// A circle in sketch coordinates: centre u, centre v, diameter.
type Circle = (f64, f64, f64);

/// Bores that one extrude can cut: same part, same face, same direction and depth.
#[derive(PartialEq)]
struct BoreFace<'a> {
    part: &'a str,
    direction: Dir,
    mouth: i64,
    depth: i64,
}

/// Every bore as one sketch of circles plus one extrude cut per face and depth. Each cut costs
/// more the more features its panel already has, so one cut per face instead of one per hole
/// makes Manufacturing detail roughly linear in the hole count (docs/perf.md, PERF-1).
fn bore_batches(ops: &[Operation]) -> Vec<Value> {
    // Keyed in micrometres so equal faces compare equal despite float noise.
    let um = |v: f64| (v * 1000.0).round() as i64;
    let mut groups: Vec<(BoreFace, Vec<Circle>)> = Vec::new();
    for op in ops {
        let Operation::Bore {
            part,
            at,
            direction,
            diameter,
            depth,
            purpose,
        } = op
        else {
            continue;
        };
        // A countersink's cone is cosmetic in the model; the sheets and CNC carry it.
        if *purpose == BorePurpose::Countersink {
            continue;
        }
        let key = BoreFace {
            part,
            direction: *direction,
            mouth: um(at.get(direction.axis)),
            depth: um(*depth),
        };
        let [u, v] = sketch_axes(direction.axis);
        let circle = (at.get(u), at.get(v), *diameter);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            // A repeated hole would only add an overlapping profile.
            Some((_, c)) if c.contains(&circle) => {}
            Some((_, c)) => c.push(circle),
            None => groups.push((key, vec![circle])),
        }
    }
    let mut cmds = Vec::new();
    let mut per_part: Vec<(&str, usize)> = Vec::new();
    for (face, circles) in groups {
        let n = match per_part.iter_mut().find(|(p, _)| *p == face.part) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                per_part.push((face.part, 1));
                1
            }
        };
        let sketch = format!("{}.Bores{n}", face.part);
        let axis = face.direction.axis;
        let [u, v] = sketch_axes(axis);
        let origin = Vec3::default().with(axis, face.mouth as f64 / 1000.0);
        cmds.push(json!({
            "command": "sketch.create",
            "params": {
                "plane": {
                    "origin": arr(origin),
                    "x_dir": arr(Vec3::default().with(u, 1.0)),
                    "y_dir": arr(Vec3::default().with(v, 1.0)),
                },
                "name": sketch,
            }
        }));
        for (cu, cv, d) in circles {
            cmds.push(json!({
                "command": "sketch.circle.center",
                "params": { "center": [round(cu), round(cv)], "diameter": round(d), "connect": false }
            }));
        }
        cmds.push(json!({ "command": "sketch.finish", "params": {} }));
        cmds.push(json!({
            "command": "solid.extrude",
            "params": {
                "sketch": sketch,
                "profiles": "all",
                "distance": face.depth as f64 / 1000.0,
                "direction": if face.direction.positive { "positive" } else { "negative" },
                "operation": "cut",
                "targets": [face.part],
            }
        }));
    }
    cmds
}

/// Every biscuit slot as the lens a plunged cutter leaves: an arc into each of the two panels,
/// meeting at the slot's ends on the joint. Slots in one plane share one sketch and one extrude,
/// as bores do (PERF-1).
fn slot_batches(cabinet: &str, ops: &[Operation]) -> Vec<Value> {
    let mut planes: Vec<SlotPlane> = Vec::new();
    for op in ops {
        let Operation::BiscuitSlot {
            parts,
            bounds,
            along,
            ..
        } = op
        else {
            continue;
        };
        // Across the joint the slot is two plunge depths; across the biscuit, its thickness.
        let [a, b] = along.others();
        let (normal, thick) = if bounds.size.get(a) >= bounds.size.get(b) {
            (a, b)
        } else {
            (b, a)
        };
        let at = (bounds.min.get(thick) * 1000.0).round() as i64;
        let i = match planes.iter().position(|p| p.axis == thick && p.at == at) {
            Some(i) => i,
            None => {
                planes.push(SlotPlane {
                    axis: thick,
                    at,
                    thickness: bounds.size.get(thick),
                    lenses: Vec::new(),
                    parts: Vec::new(),
                });
                planes.len() - 1
            }
        };
        let plane = &mut planes[i];
        let c = bounds.center();
        let (half, depth) = (bounds.size.get(*along) / 2.0, bounds.size.get(normal) / 2.0);
        plane.lenses.push([
            c.with(*along, c.get(*along) - half),
            c.with(*along, c.get(*along) + half),
            c.with(normal, c.get(normal) - depth),
            c.with(normal, c.get(normal) + depth),
        ]);
        for p in parts {
            if !plane.parts.contains(p) {
                plane.parts.push(p.clone());
            }
        }
    }
    let mut cmds = Vec::new();
    for (n, plane) in planes.iter().enumerate() {
        let sketch = format!("{cabinet}.Biscuits{}", n + 1);
        let [u, v] = sketch_axes(plane.axis);
        let uv = |p: Vec3| json!([round(p.get(u)), round(p.get(v))]);
        cmds.push(json!({
            "command": "sketch.create",
            "params": {
                "plane": {
                    "origin": arr(Vec3::default().with(plane.axis, plane.at as f64 / 1000.0)),
                    "x_dir": arr(Vec3::default().with(u, 1.0)),
                    "y_dir": arr(Vec3::default().with(v, 1.0)),
                },
                "name": sketch,
            }
        }));
        for lens in &plane.lenses {
            let points: Vec<Value> = lens_outline(lens).into_iter().map(uv).collect();
            cmds.push(json!({
                "command": "sketch.line",
                "params": { "points": points, "closed": true, "infer": false }
            }));
        }
        cmds.push(json!({ "command": "sketch.finish", "params": {} }));
        cmds.push(json!({
            "command": "solid.extrude",
            "params": {
                "sketch": sketch,
                "profiles": "all",
                "distance": round(plane.thickness),
                "direction": "positive",
                "operation": "cut",
                "targets": plane.parts,
            }
        }));
    }
    cmds
}

/// Pressed beech.
const BISCUIT_COLOUR: &str = "#d8b06a";
/// Nickel-plated steel, for hinge and runner stand-ins.
const HARDWARE_COLOUR: &str = "#9ea3a8";

/// A stand-in as one named body: its first shape makes the body, the rest join it.
fn stand_in(s: &StandIn) -> Vec<Value> {
    s.shapes
        .iter()
        .enumerate()
        .map(|(i, shape)| {
            let mut params = match shape {
                Shape::Box(b) => json!({
                    "length": round(b.size.x),
                    "width": round(b.size.y),
                    "height": round(b.size.z),
                    "corner": arr(b.min),
                }),
                Shape::Cylinder {
                    base,
                    axis,
                    diameter,
                    height,
                } => json!({
                    "diameter": round(*diameter),
                    "height": round(*height),
                    "base": arr(*base),
                    "axis": arr(Vec3::default().with(axis.axis, axis.sign())),
                }),
            };
            let p = params.as_object_mut().expect("params are an object");
            if i == 0 {
                p.insert("operation".into(), json!("new"));
                p.insert("body_name".into(), json!(s.name));
                p.insert("name".into(), json!(s.name));
            } else {
                p.insert("operation".into(), json!("join"));
                p.insert("targets".into(), json!([s.name]));
            }
            let command = match shape {
                Shape::Box(_) => "solid.box",
                Shape::Cylinder { .. } => "solid.cylinder",
            };
            json!({ "command": command, "params": params })
        })
        .collect()
}

/// A body for every biscuit, in its slot: the biscuit's lens (its length along the joint line,
/// its width split across the two panels), as thick as it is. One sketch per plane holds the
/// outlines; each biscuit is its own extrude so it is its own named body. Returns the names.
fn biscuit_bodies(cabinet: &str, ops: &[Operation], cmds: &mut Vec<Value>) -> Vec<String> {
    // Per plane (the axis across the biscuits and where they start on it): its biscuits.
    let mut planes: Vec<(Axis, i64, Vec<Biscuit>)> = Vec::new();
    for op in ops {
        let Operation::BiscuitSlot {
            bounds,
            along,
            size,
            ..
        } = op
        else {
            continue;
        };
        let [a, b] = along.others();
        let (across, thick) = if bounds.size.get(a) >= bounds.size.get(b) {
            (a, b)
        } else {
            (b, a)
        };
        let centre = bounds.center();
        let at = ((centre.get(thick) - size.thickness() / 2.0) * 1000.0).round() as i64;
        let n = planes.iter().map(|p| p.2.len()).sum::<usize>() + 1;
        let biscuit = Biscuit {
            name: format!("{cabinet}.Biscuit{n}"),
            centre,
            size: *size,
            along: *along,
            across,
        };
        match planes.iter_mut().find(|p| p.0 == thick && p.1 == at) {
            Some(p) => p.2.push(biscuit),
            None => planes.push((thick, at, vec![biscuit])),
        }
    }
    let mut names = Vec::new();
    for (i, (thick, at, biscuits)) in planes.iter().enumerate() {
        let sketch = format!("{cabinet}.BiscuitBodies{}", i + 1);
        let [u, v] = sketch_axes(*thick);
        let uv = |p: Vec3| json!([round(p.get(u)), round(p.get(v))]);
        cmds.push(json!({
            "command": "sketch.create",
            "params": {
                "plane": {
                    "origin": arr(Vec3::default().with(*thick, *at as f64 / 1000.0)),
                    "x_dir": arr(Vec3::default().with(u, 1.0)),
                    "y_dir": arr(Vec3::default().with(v, 1.0)),
                },
                "name": sketch,
            }
        }));
        for b in biscuits {
            let c = b.centre;
            let (half, bulge) = (b.size.length() / 2.0, b.size.width() / 2.0);
            let start = c.with(b.along, c.get(b.along) - half);
            let end = c.with(b.along, c.get(b.along) + half);
            for side in [-1.0, 1.0] {
                let through = c.with(b.across, c.get(b.across) + side * bulge);
                cmds.push(json!({
                    "command": "sketch.arc.three_point",
                    "params": { "start": uv(start), "end": uv(end), "through": uv(through) }
                }));
            }
        }
        cmds.push(json!({ "command": "sketch.finish", "params": {} }));
        for b in biscuits {
            cmds.push(json!({
                "command": "solid.extrude",
                "params": {
                    "sketch": sketch,
                    "profiles": [{ "point": uv(b.centre) }],
                    "distance": round(b.size.thickness()),
                    "direction": "positive",
                    "operation": "new",
                    "body_name": b.name,
                    "name": b.name,
                }
            }));
            names.push(b.name.clone());
        }
    }
    names
}

struct Biscuit {
    name: String,
    centre: Vec3,
    size: BiscuitSize,
    /// Its length runs along the joint line; its width across the joint, half in each panel.
    along: Axis,
    across: Axis,
}

/// Chords per side of a slot's lens (even, so one vertex is the apex). SolidCraft cuts true arcs
/// far more slowly (and less robustly) than flat faces, and every face a slot adds makes later
/// cuts in that panel slower, so the arc is a few chords that keep its area (see `lens_outline`).
const LENS_CHORDS: usize = 4;

/// The lens as a closed polygon: out along the arc into one panel, back along the other.
fn lens_outline([start, end, into_a, into_b]: &[Vec3; 4]) -> Vec<Vec3> {
    let mid = Vec3::new(
        (start.x + end.x) / 2.0,
        (start.y + end.y) / 2.0,
        (start.z + end.z) / 2.0,
    );
    let mut out = vec![*start];
    for apex in [into_a, into_b] {
        // The circle through start, apex and end: centre on the line from the apex through the
        // chord's middle.
        let half = dist(start, &mid);
        let sag = dist(apex, &mid);
        let r = (half * half + sag * sag) / (2.0 * sag);
        let dir = |p: &Vec3, q: &Vec3| {
            let l = dist(p, q);
            Vec3::new((q.x - p.x) / l, (q.y - p.y) / l, (q.z - p.z) / l)
        };
        let down = dir(apex, &mid);
        let centre = Vec3::new(
            apex.x + down.x * r,
            apex.y + down.y * r,
            apex.z + down.z * r,
        );
        let (a, b) = if out.len() == 1 {
            (start, end)
        } else {
            (end, start)
        };
        let (ua, ub) = (dir(&centre, a), dir(&centre, b));
        let span = (ua.x * ub.x + ua.y * ub.y + ua.z * ub.z)
            .clamp(-1.0, 1.0)
            .acos();
        let up = dir(&centre, apex);
        let along = dir(a, b);
        // The arc sampled at LENS_CHORDS + 1 points from a to b: (along the chord, height).
        let pts: Vec<(f64, f64)> = (0..=LENS_CHORDS)
            .map(|i| {
                let t = span * i as f64 / LENS_CHORDS as f64 - span / 2.0;
                (r * t.sin(), r * t.cos() - (r - sag))
            })
            .collect();
        // The chords cut corners off the arc. Lifting the vertices between the ends and the apex
        // by a common factor makes up the area exactly, while the slot stays as deep as the
        // cutter plunges (the apex does not move).
        let segment = r * r * (span / 2.0) - (r - sag) * half;
        let polygon: f64 = pts
            .windows(2)
            .map(|w| (w[1].0 - w[0].0) * (w[0].1 + w[1].1) / 2.0)
            .sum();
        let lift: f64 = (1..LENS_CHORDS)
            .filter(|&i| i != LENS_CHORDS / 2)
            .map(|i| pts[i].1 * (pts[i + 1].0 - pts[i - 1].0) / 2.0)
            .sum();
        let factor = 1.0 + (segment - polygon) / lift;
        for (i, &(x, h)) in pts.iter().enumerate().skip(1) {
            let h = if i == LENS_CHORDS / 2 || i == LENS_CHORDS {
                h
            } else {
                h * factor
            };
            out.push(Vec3::new(
                mid.x + up.x * h + along.x * x,
                mid.y + up.y * h + along.y * x,
                mid.z + up.z * h + along.z * x,
            ));
        }
    }
    // The walk ends back on start; the polyline closes itself.
    out.pop();
    out
}

fn dist(a: &Vec3, b: &Vec3) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

/// Biscuit slots that one sketch and extrude can cut: the same plane across their thickness.
struct SlotPlane {
    axis: Axis,
    /// Where the slots start along `axis`, in micrometres.
    at: i64,
    thickness: f64,
    /// Each slot's two ends on the joint and its deepest point in each panel.
    lenses: Vec<[Vec3; 4]>,
    parts: Vec<String>,
}

/// In-plane axes of a sketch whose normal is `axis`, ordered so that x × y = +axis: an extrude
/// in the "positive" direction then runs along +axis.
fn sketch_axes(axis: Axis) -> [Axis; 2] {
    match axis {
        Axis::X => [Axis::Y, Axis::Z],
        Axis::Y => [Axis::Z, Axis::X],
        Axis::Z => [Axis::X, Axis::Y],
    }
}

/// Cuts away what lies above the arch in a front standing in the XZ plane: a sketch on its face
/// closed by the arc, extruded through it.
fn arch_cut(p: &Part, centre: Vec3, radius: f64) -> Vec<Value> {
    let t = p.thickness_axis;
    let [u, v] = sketch_axes(t);
    let b = p.bounds;
    let (x0, x1, top) = (b.min.x, b.max().x, b.max().z);
    let under = |x: f64| centre.z + (radius * radius - (x - centre.x).powi(2)).max(0.0).sqrt();
    let at = |x: f64, z: f64| {
        let w = Vec3::new(x, b.min.y, z);
        json!([round(w.get(u)), round(w.get(v))])
    };
    let mid = (x0 + x1) / 2.0;
    let sketch = format!("{}.Arch", p.name);
    let above = top + 1.0;
    vec![
        json!({
            "command": "sketch.create",
            "params": {
                "plane": {
                    "origin": arr(Vec3::default().with(t, b.min.get(t))),
                    "x_dir": arr(Vec3::default().with(u, 1.0)),
                    "y_dir": arr(Vec3::default().with(v, 1.0)),
                },
                "name": sketch,
            }
        }),
        json!({
            "command": "sketch.line",
            "params": { "points": [at(x1, under(x1)), at(x1, above), at(x0, above), at(x0, under(x0))] }
        }),
        json!({
            "command": "sketch.arc.three_point",
            "params": { "start": at(x0, under(x0)), "end": at(x1, under(x1)), "through": at(mid, under(mid)) }
        }),
        json!({ "command": "sketch.finish", "params": {} }),
        json!({
            "command": "solid.extrude",
            "params": {
                "sketch": sketch,
                "profiles": "all",
                "distance": round(b.size.get(t)),
                "direction": "positive",
                "operation": "cut",
                "targets": [p.name],
            }
        }),
    ]
}

fn cut_box(min: Vec3, size: Vec3, targets: &[String]) -> Value {
    json!({
        "command": "solid.box",
        "params": {
            "length": round(size.x),
            "width": round(size.y),
            "height": round(size.z),
            "corner": arr(min),
            "operation": "cut",
            "targets": targets,
        }
    })
}

fn rounded_cutout(part: &str, b: Aabb, r: f64, n: usize) -> Vec<Value> {
    let (lo, hi) = (b.min, b.max());
    let name = format!("{part}.Opening{n}");
    let mut commands = vec![
        json!({"command":"sketch.create","params":{"name":name,"plane":{
        "origin":[0,0,lo.z],"x_dir":[1,0,0],"y_dir":[0,1,0]}}}),
    ];
    let corners = [
        (lo.x + r, lo.y + r, -1.0, -1.0),
        (hi.x - r, lo.y + r, 1.0, -1.0),
        (hi.x - r, hi.y - r, 1.0, 1.0),
        (lo.x + r, hi.y - r, -1.0, 1.0),
    ];
    for (i, &(x, y, sx, sy)) in corners.iter().enumerate() {
        let start = if i % 2 == 0 {
            [x + sx * r, y]
        } else {
            [x, y + sy * r]
        };
        let end = if i % 2 == 0 {
            [x, y + sy * r]
        } else {
            [x + sx * r, y]
        };
        let &(nx, ny, nsx, nsy) = &corners[(i + 1) % 4];
        let next = if (i + 1) % 2 == 0 {
            [nx + nsx * r, ny]
        } else {
            [nx, ny + nsy * r]
        };
        commands.push(
            json!({"command":"sketch.arc.three_point","params":{"start":start,"end":end,
            "through":[x+sx*r/std::f64::consts::SQRT_2,y+sy*r/std::f64::consts::SQRT_2]}}),
        );
        if (end[0] - next[0]).abs() + (end[1] - next[1]).abs() > 1e-6 {
            commands.push(json!({"command":"sketch.line","params":{"points":[end,next]}}));
        }
    }
    commands.push(json!({"command":"sketch.finish","params":{}}));
    commands.push(
        json!({"command":"solid.extrude","params":{"sketch":name,"profiles":"all",
        "distance":b.size.z,"direction":"positive","operation":"cut","targets":[part]}}),
    );
    commands
}

/// A finite triangular cut: stone mitres can stop at an apron rather than bevel a whole waterfall.
fn mitre_cut(part: &str, at: Vec3, b: Aabb, n: usize) -> Vec<Value> {
    let along = Axis::ALL
        .into_iter()
        .find(|&a| at.get(a) > b.min.get(a) + 1e-6 && at.get(a) < b.max().get(a) - 1e-6)
        .expect("mitre has an edge direction");
    let [u, v] = along.others();
    let other = |a| {
        if (at.get(a) - b.min.get(a)).abs() < 1e-6 {
            b.max().get(a)
        } else {
            b.min.get(a)
        }
    };
    let p = [at.get(u), at.get(v)];
    let name = format!("{part}.Mitre{n}");
    vec![
        json!({"command":"sketch.create", "params":{"name":name,"plane":{
            "origin":arr(Vec3::default().with(along,b.min.get(along))),
            "x_dir":arr(Vec3::default().with(u,1.0)), "y_dir":arr(Vec3::default().with(v,1.0))}}}),
        json!({"command":"sketch.line", "params":{"points":[p,[other(u),p[1]],[p[0],other(v)],p]}}),
        json!({"command":"sketch.finish","params":{}}),
        json!({"command":"solid.extrude", "params":{"sketch":name,"profiles":"all","distance":b.size.get(along),
            "direction":if along == Axis::Y {"negative"} else {"positive"},"operation":"cut","targets":[part]}}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cabinet_core::{Cabinet, CabinetKind, build_cabinet};

    fn batten() -> LiningSection {
        LiningSection {
            module: 25.0,
            points: vec![[0.0, 0.0], [0.0, 5.1], [6.0, 5.1], [6.0, 0.0], [25.0, 0.0]],
        }
    }

    #[test]
    fn a_painted_board_takes_its_colour_and_finishes_shine_in_solidcraft() {
        let mut cab = Cabinet::new("B01", CabinetKind::Base);
        cab.cladding.left = true;
        cab.cladding.board = "primed".into();
        let list = build_cabinet(&cab).unwrap();
        let paints = [("primed".to_string(), ("#324158".to_string(), 0.42))].into();
        let cmds = board_paints(&list, &paints);
        let assign = cmds
            .iter()
            .find(|c| c["command"] == "appearance.assign")
            .unwrap();
        assert_eq!(assign["params"]["bodies"][0], "B01.SeenEndLeft");
        assert_eq!(assign["params"]["color"], "#324158");
        assert_eq!(assign["params"]["pbr"]["roughness"], 0.42);
        assert!(board_paints(&list, &Default::default()).is_empty());
    }

    #[test]
    fn a_lining_has_a_groove_per_module_and_the_last_is_cut_at_the_edge() {
        let outlines = groove_outlines(&batten(), 53.0);
        assert_eq!(outlines.len(), 3);
        assert!(outlines[2].iter().all(|p| p[0] <= 53.0));
        assert!((outlines[2][0][0] - 50.0).abs() < 1e-9);
        // Each runs above the face, so nothing is left standing on it.
        assert!(outlines.iter().all(|o| o.iter().any(|p| p[1] < 0.0)));
    }

    #[test]
    fn a_curved_section_is_one_groove_however_many_points_it_has() {
        let scallop = LiningSection {
            module: 42.0,
            points: vec![
                [0.0, 0.0],
                [3.0, 0.0],
                [10.0, 3.0],
                [22.5, 5.0],
                [35.0, 3.0],
                [42.0, 0.0],
            ],
        };
        assert_eq!(groove_outlines(&scallop, 84.0).len(), 2);
    }

    #[test]
    fn a_seen_end_is_routed_on_the_side_away_from_its_cabinet() {
        let mut cab = Cabinet::new("B01", CabinetKind::Base);
        cab.cladding.left = true;
        let list = build_cabinet(&cab).unwrap();
        let end = list.part("B01.SeenEndLeft").unwrap();
        let cut = lining_cut(end, &batten(), 300.0);
        let first = &cut[1]["params"]["points"][0];
        // The groove's floor is 5.1 in from the outer face.
        assert!(
            (first[0].as_f64().unwrap() - (end.bounds.min.x + 5.1)).abs() < 1e-6
                || first[0].as_f64().unwrap() <= end.bounds.min.x + 5.1
        );
        assert_eq!(cut.last().unwrap()["params"]["operation"], "cut");
        assert_eq!(
            cut.last().unwrap()["params"]["targets"][0],
            "B01.SeenEndLeft"
        );
    }

    #[test]
    fn design_detail_makes_one_box_per_part() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        let cmds = emit_cabinet(&list, Detail::Design, None);
        let boxes = cmds.iter().filter(|c| c["command"] == "solid.box").count();
        // A box per panel, and each leg's mounting plate: legs come at every detail level.
        let legs = stand_ins(&list)
            .iter()
            .filter(|s| s.name.contains(".Leg"))
            .count();
        assert_eq!(legs, 4);
        assert_eq!(boxes, list.parts.len() + legs);
        assert_eq!(cmds.first().unwrap()["command"], "component.create");
        assert_eq!(cmds.last().unwrap()["command"], "component.activate");
    }

    fn cuts(cmds: &[Value], command: &str) -> usize {
        cmds.iter()
            .filter(|c| c["command"] == command && c["params"]["operation"] == "cut")
            .count()
    }

    fn count(cmds: &[Value], command: &str) -> usize {
        cmds.iter().filter(|c| c["command"] == command).count()
    }

    fn bore(part: &str, at: Vec3, direction: Dir, diameter: f64, depth: f64) -> Operation {
        Operation::Bore {
            part: part.into(),
            at,
            direction,
            diameter,
            depth,
            purpose: BorePurpose::ShelfPin,
        }
    }

    #[test]
    fn manufacturing_detail_cuts_every_slot_and_groove_as_a_box() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        // Cuts only: stand-in hardware is built from boxes too.
        let boxes = |d| cuts(&emit_cabinet(&list, d, None), "solid.box");
        let box_ops = list
            .operations
            .iter()
            .filter(|o| !matches!(o, Operation::Bore { .. }))
            .count();
        assert_eq!(
            boxes(Detail::Manufacturing) - boxes(Detail::Design),
            box_ops
        );
        let grooves = list
            .operations
            .iter()
            .filter(|o| matches!(o, Operation::Groove { .. }))
            .count();
        assert_eq!(boxes(Detail::Exact) - boxes(Detail::Design), grooves);
    }

    #[test]
    fn manufacturing_detail_puts_a_coloured_biscuit_body_in_every_slot() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        let slots = list
            .operations
            .iter()
            .filter(|o| matches!(o, Operation::BiscuitSlot { .. }))
            .count();
        for detail in [Detail::Manufacturing, Detail::Exact] {
            let cmds = emit_cabinet(&list, detail, None);
            let bodies: Vec<_> = cmds
                .iter()
                .filter(|c| c["command"] == "solid.extrude" && c["params"]["operation"] == "new")
                .collect();
            assert_eq!(bodies.len(), slots);
            assert_eq!(bodies[0]["params"]["body_name"], "B01.Biscuit1");
            let paint = cmds
                .iter()
                .find(|c| {
                    c["command"] == "appearance.assign" && c["params"]["color"] == BISCUIT_COLOUR
                })
                .unwrap();
            assert_eq!(paint["params"]["bodies"].as_array().unwrap().len(), slots);
        }
        let design = emit_cabinet(&list, Detail::Design, None);
        assert!(
            !design
                .iter()
                .any(|c| c["params"]["operation"] == "new" && c["command"] == "solid.extrude")
        );
    }

    #[test]
    fn supplier_models_replace_their_stand_ins_and_go_in_one_insert_each() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        let real = vec!["B01.Hinge1".to_string()];
        let cmds = emit_cabinet_with(&list, Detail::Manufacturing, None, &real);
        let names: Vec<_> = cmds
            .iter()
            .filter_map(|c| c["params"]["body_name"].as_str())
            .collect();
        assert!(!names.contains(&"B01.Hinge1"));
        assert!(names.contains(&"B01.Hinge2"));
        let model = crate::vendor::VendorInstance {
            name: "B01.Hinge1".into(),
            item: "blum.clip-top-blumotion.110.overlay".into(),
            article: "71B3550".into(),
            step: "/cad/71B3550.step".into(),
            stl: "/cad/mesh/71B3550.stl".into(),
            transform: [
                1.0, 0.0, 0.0, 16.0, 0.0, 0.0, -1.0, 38.3, 0.0, 1.0, 0.0, 250.0,
            ],
        };
        let ins = hardware_inserts("B01", &[model]);
        assert_eq!(ins.len(), 3);
        assert_eq!(ins[0]["params"]["component"], "B01");
        assert_eq!(ins[1]["command"], "file.insert_step");
        assert_eq!(ins[1]["params"]["name"], "B01.Hinge1");
        assert_eq!(ins[2]["params"]["component"], "root");
    }

    /// SolidCraft 0.50 takes seconds to import a supplier file: a cabinet's four legs were most of
    /// its build. A file placed again is copied from the first, and moved to its own place.
    #[test]
    fn a_model_placed_again_is_a_copy_moved_to_its_own_place() {
        let leg = |name: &str, t: [f64; 12]| crate::vendor::VendorInstance {
            name: name.into(),
            item: "hafele.axilo.leg".into(),
            article: "637.76.355".into(),
            step: "/cad/637.76.355.stp".into(),
            stl: "/cad/mesh/637.76.355.stl".into(),
            transform: t,
        };
        let a = [
            0.0, -1.0, 0.0, 40.0, 1.0, 0.0, 0.0, 60.0, 0.0, 0.0, 1.0, 0.0,
        ];
        let b = [
            1.0, 0.0, 0.0, 560.0, 0.0, 1.0, 0.0, 60.0, 0.0, 0.0, 1.0, 0.0,
        ];
        let ins = hardware_inserts("B01", &[leg("B01.Leg1", a), leg("B01.Leg2", b)]);
        let commands: Vec<_> = ins.iter().map(|c| c["command"].as_str().unwrap()).collect();
        assert_eq!(
            commands,
            [
                "component.activate",
                "file.insert_step",
                "occurrence.copy",
                "occurrence.move",
                "component.activate"
            ]
        );
        assert_eq!(ins[2]["params"]["component"], "B01.Leg1");
        assert_eq!(ins[3]["params"]["occurrence"], "B01.Leg1:2");
        // SolidCraft composes the move with the placement copied: it lands the copy at b.
        let m: Vec<f64> = ins[3]["params"]["matrix"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let landed = compose(&m, &a);
        for (x, y) in landed.iter().zip(b) {
            assert!((x - y).abs() < 1e-6, "{landed:?}");
        }
    }

    /// The owner's Design-level builds had no handles at all: only Manufacturing put models in.
    #[test]
    fn handles_go_in_at_every_detail_level_and_other_models_only_for_manufacturing() {
        use crate::vendor::VendorModel;
        let mut cab = Cabinet::new("B01", CabinetKind::Base);
        cab.standard.handle_range = cabinet_core::model::HandleRange::Abi;
        cab.standard.handle_style = "handle.abi.tezra-220.brushed-brass".into();
        let list = build_cabinet(&cab).unwrap();
        let placements = cabinet_core::cad::cad_placements(&list);
        let hinge = placements
            .iter()
            .find(|p| p.name.contains("Hinge"))
            .unwrap();
        let model = |article: &str| VendorModel {
            article: article.into(),
            step: format!("/cad/{article}.stl").into(),
            stl: format!("/cad/{article}.stl").into(),
            min: [0.0; 3],
            max: [1.0; 3],
        };
        let index = [model("ABI-TEZRA-220"), model(&hinge.article)];
        let names = |d| {
            models_for(d, &placements, &index)
                .into_iter()
                .map(|m| m.name)
                .collect::<Vec<_>>()
        };
        let design = names(Detail::Design);
        assert_eq!(design, ["B01.Handle1"]);
        let full = names(Detail::Manufacturing);
        assert!(full.iter().any(|n| n.contains("Handle")));
        assert!(full.iter().any(|n| n.contains("Hinge")));
    }

    /// The owner's render of a sink cabinet had the cut-out but no sink.
    #[test]
    fn a_catalog_sink_goes_in_at_design_detail() {
        use crate::vendor::VendorModel;
        use cabinet_core::geom::Vec3;
        use cabinet_core::run::{Benchtop, Run, RunItem, build_run};
        let sink = Cabinet::new("S01", CabinetKind::Sink);
        let top: Benchtop = serde_json::from_value(json!({"id": "BT1", "thickness": 20,
            "cutouts": [{"over": "S01", "kind": "sink", "width": 1, "depth": 1,
            "product": "sink.abi.seba-single-sink-550mm"}]}))
        .unwrap();
        let lists = build_run(&Run {
            origin: Vec3::default(),
            items: vec![RunItem::Cabinet(Box::new(sink)), RunItem::Benchtop(top)],
        })
        .unwrap();
        let placements = cabinet_core::cad::cad_placements(&lists[1]);
        let article = "ABI-SINK-SEBA-SINGLE-SINK-550MM";
        let index = [VendorModel {
            article: article.into(),
            step: format!("/cad/{article}.stl").into(),
            stl: format!("/cad/{article}.stl").into(),
            min: [0.0; 3],
            max: [1.0; 3],
        }];
        let names: Vec<_> = models_for(Detail::Design, &placements, &index)
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(names, ["BT1.Sink1"]);
    }

    #[test]
    fn design_detail_builds_the_opening_hardware_that_was_picked() {
        use cabinet_core::model::Opening;
        for (opening, tag) in [(Opening::ServoDrive, ".Servo"), (Opening::TipOn, ".TipOn")] {
            let mut bank = Cabinet::new("D01", CabinetKind::DrawerBank);
            bank.standard.opening = opening;
            let list = build_cabinet(&bank).unwrap();
            let text = serde_json::to_string(&emit_cabinet(&list, Detail::Design, None)).unwrap();
            assert!(text.contains(&format!("D01{tag}")), "{opening:?}");
        }
    }

    /// `file.insert_mesh` takes no matrix, so a mesh model has to be moved into place, or every
    /// handle lands at the origin. Its finish goes on too: an STL carries no colour.
    #[test]
    fn a_mesh_model_is_moved_to_its_place_and_coloured_after_it_goes_in() {
        let transform = [
            0.0, 0.0, -1.0, 564.0, 0.0, 1.0, 0.0, -18.0, 1.0, 0.0, 0.0, 708.0,
        ];
        let model = crate::vendor::VendorInstance {
            name: "B01.Handle1".into(),
            item: "handle.abi.tezra-220.brushed-brass".into(),
            article: "ABI-TEZRA-220".into(),
            step: "/cad/abi/ABI-TEZRA-220.stl".into(),
            stl: "/cad/abi/ABI-TEZRA-220.stl".into(),
            transform,
        };
        let ins = hardware_inserts("B01", &[model]);
        let names: Vec<_> = ins.iter().map(|c| c["command"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "component.activate",
                "file.insert_mesh",
                "occurrence.move",
                "appearance.assign",
                "component.activate"
            ]
        );
        assert_eq!(ins[2]["params"]["occurrence"], "B01.Handle1:1");
        assert_eq!(ins[2]["params"]["matrix"][3], 564.0);
        assert_eq!(ins[3]["params"]["color"], "#ca9a3a");
    }

    #[test]
    fn manufacturing_detail_adds_a_named_grey_stand_in_per_hinge_and_runner() {
        let list = build_cabinet(&Cabinet::new("D01", CabinetKind::DrawerBank)).unwrap();
        let expected: Vec<_> = stand_ins(&list)
            .into_iter()
            .filter(|s| !s.name.contains(".Leg") && !s.name.contains(".Handle"))
            .collect();
        assert!(!expected.is_empty());
        let named = |cmds: &[Value]| {
            cmds.iter()
                .filter(|c| c["params"]["operation"] == "new")
                .filter_map(|c| c["params"]["body_name"].as_str().map(String::from))
                .filter(|n| {
                    ["Runner", "BoxSide", "Hinge", "Plate"]
                        .iter()
                        .any(|p| n.contains(p))
                })
                .collect::<Vec<_>>()
        };
        let cmds = emit_cabinet(&list, Detail::Manufacturing, None);
        assert_eq!(
            named(&cmds),
            expected.iter().map(|s| s.name.clone()).collect::<Vec<_>>()
        );
        let joins = cmds
            .iter()
            .filter(|c| c["params"]["operation"] == "join")
            .count();
        // Every stand-in's extra shapes join onto its first, the legs' included.
        let shapes: usize = stand_ins(&list).iter().map(|s| s.shapes.len() - 1).sum();
        assert_eq!(joins, shapes);
        assert!(cmds.iter().any(
            |c| c["command"] == "appearance.assign" && c["params"]["color"] == HARDWARE_COLOUR
        ));
        assert!(named(&emit_cabinet(&list, Detail::Design, None)).is_empty());
    }

    /// Without supplier models (the SolidCraft plugin has none) a design still shows its handles.
    #[test]
    fn design_detail_draws_a_stand_in_handle_where_no_model_replaces_it() {
        let list = build_cabinet(&Cabinet::new("D01", CabinetKind::DrawerBank)).unwrap();
        let bodies = |cmds: &[Value]| {
            cmds.iter()
                .filter_map(|c| c["params"]["body_name"].as_str())
                .filter(|n| n.contains(".Handle"))
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let all = bodies(&emit_cabinet(&list, Detail::Design, None));
        assert_eq!(all, ["D01.Handle1", "D01.Handle2", "D01.Handle3"]);
        let real = vec!["D01.Handle2".to_string()];
        let some = bodies(&emit_cabinet_with(&list, Detail::Design, None, &real));
        assert_eq!(some, ["D01.Handle1", "D01.Handle3"]);
    }

    #[test]
    fn exact_detail_cuts_every_biscuit_slot_as_a_lens_batched_per_plane() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        let cmds = emit_cabinet(&list, Detail::Exact, None);
        let slots = list
            .operations
            .iter()
            .filter(|o| matches!(o, Operation::BiscuitSlot { .. }))
            .count();
        assert!(slots > 0);
        assert_eq!(count(&cmds, "sketch.line"), slots);
        let sketches = cmds
            .iter()
            .filter(|c| c["command"] == "sketch.create")
            .filter(|c| c["params"]["name"].as_str().unwrap().contains("Biscuits"))
            .count();
        assert!(sketches < slots, "slots share sketches");
    }

    #[test]
    fn a_lens_outline_has_the_area_of_the_cutter_circle_segments() {
        // A #20 slot along X across a joint at y = 0: 12.5 mm deep into each panel.
        let (r, d) = (50.0_f64, 12.5);
        let half = (r * r - (r - d) * (r - d)).sqrt();
        let lens = [
            Vec3::new(-half, 0.0, 0.0),
            Vec3::new(half, 0.0, 0.0),
            Vec3::new(0.0, -d, 0.0),
            Vec3::new(0.0, d, 0.0),
        ];
        let pts = lens_outline(&lens);
        assert_eq!(pts.len(), 2 * LENS_CHORDS);
        assert_eq!(pts[0], lens[0]);
        assert!(pts.iter().all(|p| p.z == 0.0), "flat in the slot's plane");
        // Shoelace area against two circular segments.
        let area: f64 = (0..pts.len())
            .map(|i| {
                let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
                p.x * q.y - q.x * p.y
            })
            .sum::<f64>()
            .abs()
            / 2.0;
        let segment = r * r * ((r - d) / r).acos() - (r - d) * half;
        assert!(
            (area - 2.0 * segment).abs() < 1e-9 * area,
            "{area} vs {}",
            2.0 * segment
        );
        // No deeper than the cutter plunges.
        let deepest = pts.iter().map(|p| p.y.abs()).fold(0.0, f64::max);
        assert!((deepest - d).abs() < 1e-9, "{deepest}");
    }

    #[test]
    fn manufacturing_detail_draws_every_bore_as_a_circle_and_never_a_cylinder() {
        let list = build_cabinet(&Cabinet::new("T01", CabinetKind::Tall)).unwrap();
        let cmds = emit_cabinet(&list, Detail::Manufacturing, None);
        let bores = list
            .operations
            .iter()
            .filter(|o| {
                matches!(o, Operation::Bore { purpose, .. } if *purpose != BorePurpose::Countersink)
            })
            .count();
        assert_eq!(count(&cmds, "sketch.circle.center"), bores);
        assert_eq!(cuts(&cmds, "solid.cylinder"), 0);
        let bore_cuts = cmds
            .iter()
            .filter(|c| c["command"] == "solid.extrude" && c["params"]["operation"] == "cut")
            .count();
        let bore_sketches = cmds
            .iter()
            .filter(|c| c["command"] == "sketch.create")
            .filter(|c| c["params"]["name"].as_str().unwrap().contains(".Bores"))
            .count();
        assert_eq!(bore_sketches, bore_cuts);
        assert!(bore_cuts * 4 < bores, "bores are batched");
    }

    #[test]
    fn bores_on_one_face_at_one_depth_are_one_extrude() {
        use cabinet_core::part::Dir;
        let into = Dir::new(Axis::X, false);
        let ops: Vec<Operation> = (0..5)
            .map(|i| {
                bore(
                    "P",
                    Vec3::new(16.0, 37.0, 100.0 + 32.0 * i as f64),
                    into,
                    5.0,
                    10.0,
                )
            })
            .collect();
        let cmds = bore_batches(&ops);
        assert_eq!(count(&cmds, "solid.extrude"), 1);
        assert_eq!(count(&cmds, "sketch.circle.center"), 5);
        let plane = &cmds[0]["params"]["plane"];
        assert_eq!(plane["origin"], json!([16.0, 0.0, 0.0]));
        assert_eq!(cmds[1]["params"]["center"], json!([37.0, 100.0]));
        let extrude = cmds.last().unwrap();
        assert_eq!(extrude["params"]["direction"], "negative");
        assert_eq!(extrude["params"]["distance"], json!(10.0));
        assert_eq!(extrude["params"]["targets"], json!(["P"]));
    }

    #[test]
    fn bores_differing_in_depth_face_or_direction_get_their_own_extrude() {
        use cabinet_core::part::Dir;
        let at = Vec3::new(16.0, 37.0, 100.0);
        let ops = vec![
            bore("P", at, Dir::new(Axis::X, false), 5.0, 10.0),
            bore(
                "P",
                at.with(Axis::Z, 132.0),
                Dir::new(Axis::X, false),
                5.0,
                13.0,
            ),
            bore(
                "P",
                at.with(Axis::X, 0.0),
                Dir::new(Axis::X, true),
                5.0,
                10.0,
            ),
            bore("Q", at, Dir::new(Axis::X, false), 5.0, 10.0),
        ];
        let cmds = bore_batches(&ops);
        assert_eq!(count(&cmds, "solid.extrude"), 4);
        let names: Vec<&str> = cmds
            .iter()
            .filter(|c| c["command"] == "sketch.create")
            .map(|c| c["params"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["P.Bores1", "P.Bores2", "P.Bores3", "Q.Bores1"]);
    }

    #[test]
    fn a_repeated_bore_is_drawn_once() {
        use cabinet_core::part::Dir;
        let b = bore(
            "P",
            Vec3::new(16.0, 37.0, 100.0),
            Dir::new(Axis::X, false),
            5.0,
            10.0,
        );
        let cmds = bore_batches(&[b.clone(), b]);
        assert_eq!(count(&cmds, "sketch.circle.center"), 1);
    }

    fn listing(name: &str, transform: Value) -> Value {
        json!({ "components": [
            { "id": 0, "name": "Untitled", "occurrences": [] },
            { "id": 4, "name": name, "occurrences": [
                { "id": 5, "name": format!("{name}:1"), "transform": transform }
            ] }
        ] })
    }

    #[test]
    fn a_cabinet_not_in_the_design_is_built_without_a_delete() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        let l = listing(
            "W01",
            json!([[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]),
        );
        let existing = find_existing(&l, "B01");
        assert_eq!(existing, None);
        let cmds = replace_cabinet(&list, Detail::Design, None, existing.as_ref(), &[]);
        assert_eq!(cmds, emit_cabinet(&list, Detail::Design, None));
    }

    #[test]
    fn a_rebuild_in_place_deletes_first_and_moves_nothing() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        let l = listing(
            "B01",
            json!([[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]),
        );
        let existing = find_existing(&l, "B01").unwrap();
        assert_eq!(existing.moved, None);
        let cmds = replace_cabinet(&list, Detail::Design, None, Some(&existing), &[]);
        assert_eq!(cmds[0]["command"], "component.delete");
        assert_eq!(cmds[0]["params"]["component"], "B01");
        assert_eq!(count(&cmds, "occurrence.move"), 0);
    }

    #[test]
    fn a_rebuild_of_a_moved_cabinet_puts_it_back_where_the_user_moved_it() {
        let list = build_cabinet(&Cabinet::new("B01", CabinetKind::Base)).unwrap();
        // Turned 90° about Z and moved to (500, 10, 0), as SolidCraft lists it: columns.
        let l = listing(
            "B01",
            json!([[0, 1, 0, 0], [-1, 0, 0, 0], [0, 0, 1, 0], [500, 10, 0, 1]]),
        );
        let existing = find_existing(&l, "B01").unwrap();
        let cmds = replace_cabinet(&list, Detail::Design, None, Some(&existing), &[]);
        let mv = cmds.last().unwrap();
        assert_eq!(mv["command"], "occurrence.move");
        assert_eq!(mv["params"]["occurrence"], "B01:1");
        // Ungrounded first: SolidCraft 0.22 grounds a design's first part and refuses to move it.
        let ground = &cmds[cmds.len() - 2];
        assert_eq!(ground["command"], "occurrence.ground");
        assert_eq!(ground["params"]["grounded"], false);
        assert_eq!(mv["params"]["space"], "world");
        assert_eq!(
            mv["params"]["matrix"],
            json!([
                0.0, -1.0, 0.0, 500.0, 1.0, 0.0, 0.0, 10.0, 0.0, 0.0, 1.0, 0.0
            ])
        );
    }

    #[test]
    fn sketch_axes_make_a_right_handed_frame_around_the_normal() {
        for axis in Axis::ALL {
            let [u, v] = sketch_axes(axis);
            let (a, b) = (Vec3::default().with(u, 1.0), Vec3::default().with(v, 1.0));
            let cross = Vec3::new(
                a.y * b.z - a.z * b.y,
                a.z * b.x - a.x * b.z,
                a.x * b.y - a.y * b.x,
            );
            assert_eq!(cross, Vec3::default().with(axis, 1.0));
        }
    }

    #[test]
    fn a_tiled_splashback_is_a_bed_with_a_body_per_tile_and_real_joints() {
        use cabinet_core::tiling::{TileField, TilePattern, TileSpec};
        let field = TileField {
            name: "S1.Tiles".into(),
            bounds: cabinet_core::geom::Aabb::new(
                Vec3::new(0.0, 570.0, 900.0),
                Vec3::new(604.0, 10.0, 202.0),
            ),
            spec: TileSpec {
                tile_width: 300.0,
                tile_height: 100.0,
                grout: 2.0,
                pattern: TilePattern::Stack,
                colour: "#FFFFFF".into(),
                grout_colour: "#888888".into(),
            },
        };
        let mut cmds = Vec::new();
        emit_tiles(&field, &mut cmds);
        let boxes: Vec<_> = cmds
            .iter()
            .filter(|c| c["command"] == "solid.box")
            .collect();
        assert_eq!(boxes.len(), 1 + field.spec.layout(604.0, 202.0).len());
        let colours: Vec<_> = cmds
            .iter()
            .filter(|c| c["command"] == "appearance.assign")
            .map(|c| c["params"]["color"].as_str().unwrap())
            .collect();
        assert_eq!(colours, ["#888888", "#FFFFFF"]);
    }

    #[test]
    fn design_detail_still_cuts_the_holes_a_legs_plate_fixes_into() {
        let mut cab = cabinet_core::Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.toe_kick = cabinet_core::model::ToeKick::LegsAndPlinth;
        let list = cabinet_core::build_cabinet(&cab).unwrap();
        let cmds = emit_cabinet(&list, Detail::Design, None);
        assert!(
            cmds.iter()
                .any(|c| c["command"] == "solid.extrude" && c["params"]["operation"] == "cut")
        );
        assert!(cmds.iter().any(|c| c["command"] == "sketch.circle.center"));
    }

    #[test]
    fn a_mirrored_model_of_two_files_moves_each_mesh_by_its_own_name() {
        let inst = |file: &str| crate::vendor::VendorInstance {
            name: "W01.LiftArm1".into(),
            item: "blum.aventos.hf-top.lever-arm.22f3500".into(),
            article: "22F3500".into(),
            step: file.into(),
            stl: file.into(),
            transform: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        };
        let cmds = hardware_inserts("W01", &[inst("a__mirror.stl"), inst("b__mirror.stl")]);
        let moved: Vec<_> = cmds
            .iter()
            .filter(|c| c["command"] == "occurrence.move")
            .map(|c| c["params"]["occurrence"].as_str().unwrap())
            .collect();
        assert_eq!(moved, ["W01.LiftArm1:1", "W01.LiftArm1 2:1"]);
    }

    #[test]
    fn a_built_cabinet_takes_its_boards_colours_with_a_panel_following_its_frame() {
        let mut cab = cabinet_core::Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.door_style = cabinet_core::model::DoorStyle::Shaker;
        cab.standard.front_board = "green".into();
        let list = cabinet_core::build_cabinet(&cab).unwrap();
        let colours = [("green".to_string(), "#00ff00".to_string())]
            .into_iter()
            .collect();
        let cmds = board_colours(&list, &colours);
        let bodies = cmds
            .iter()
            .find(|c| c["command"] == "appearance.assign")
            .unwrap()["params"]["bodies"]
            .as_array()
            .unwrap();
        assert!(
            bodies
                .iter()
                .any(|b| b.as_str().unwrap().ends_with("Panel"))
        );
        assert!(bodies.iter().any(|b| b.as_str().unwrap().contains("Stile")));
    }
}
