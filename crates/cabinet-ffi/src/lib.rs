//! The macOS app's view of the Rust core. Cabinets cross the boundary as JSON (the same JSON
//! stored in SolidCraft designs), results as small typed records the SwiftUI views draw directly.

use cabinet_core::cad::cad_placements;
use cabinet_core::cutlist::{CutList, cut_list_with_tapes, to_csv};
use cabinet_core::model::BoardSlot;
use cabinet_core::project::Piece;
use cabinet_core::run::Walls;
use cabinet_core::{
    Cabinet, CabinetKind, ConstructionStandard, PartList, Project, Run, RunItem, build_cabinet,
    build_run, laid_out,
};
use solidcraft_bridge::boxes::{cuboid, selected_bodies};
use solidcraft_bridge::{
    Client, Detail, find_existing, hardware_inserts, models_for, replace_cabinet, vendor,
};
use std::path::Path;

mod blender;
pub use blender::write_blender_job;
mod revit;
pub use revit::{RevitImage, revit_images, write_revit_package};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CoreError {
    #[error("{message}")]
    Invalid { message: String },
    #[error("{message}")]
    SolidCraft { message: String },
}

fn invalid(e: impl std::fmt::Display) -> CoreError {
    CoreError::Invalid {
        message: e.to_string(),
    }
}

fn parse(json: &str) -> Result<Cabinet, CoreError> {
    serde_json::from_str(json).map_err(invalid)
}

/// One panel as a box, for the app's 3D preview.
#[derive(uniffi::Record)]
pub struct PanelBox {
    /// Finite mitre cuts: min, max and corner point, nine values per triangular prism.
    pub mitres: Vec<f64>,
    /// Rectangular clearances in supports: min/max, six values per cut.
    pub voids: Vec<f64>,
    pub name: String,
    pub role: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub width: f64,
    pub depth: f64,
    pub height: f64,
    pub is_front: bool,
    /// A door's hinged edge, `left` or `right`; empty for other parts. A shaker door's frame
    /// members and panel all carry their door's.
    pub hinged: String,
    /// The hinge line (x, y at the front face) the door swings about, when `hinged` is set.
    pub hinge_x: f64,
    pub hinge_y: f64,
    /// Part of a drawer: it slides out with the drawer in the open view. A shaker drawer front's
    /// members and its handle go too.
    pub slides: bool,
    /// An arched top: the arch's centre x and z and its radius. Empty on a square top.
    pub arch: Vec<f64>,
    /// Catalog board id, or empty for the standard's generic board.
    pub board: String,
    /// The axis the decor's grain runs along in the cabinet frame (`x`, `y`, `z`), or empty.
    pub grain: String,
    /// A rebate cut along one whole edge of the part, through it along that edge: a side's
    /// toe-kick notch, a front's routed finger pull. Its box as min x, y, z, max x, y, z; empty
    /// without one. The part is the two boxes it leaves.
    pub rebate: Vec<f64>,
    /// A sharknose: a point on the edge the bevel cuts off, in `rebate`'s box (x, y, z), so the
    /// part keeps the slope, not the step. Empty without one.
    pub bevel: Vec<f64>,
    /// Openings right through it, four numbers each: min x, min z, max x, max z (a drawer frame's).
    pub openings: Vec<f64>,
    /// Standing at an angle: degrees, and the Y and Z of the line across it that it turns about.
    pub tilt: Vec<f64>,
    /// A supplier handle model to draw in place of this panel's box (ABI-3): the article naming
    /// `vendor-cad/abi/<article>.stl`. Empty for every other panel; the box draws then.
    pub mesh: String,
    /// The handle model's placement: model mm → cabinet mm, row-major 3 × 4. Empty without one.
    pub mesh_transform: Vec<f64>,
}

#[derive(uniffi::Record)]
pub struct BuildSummary {
    pub panels: Vec<PanelBox>,
    pub operations: u32,
    pub biscuits: u32,
    pub screws: u32,
    pub hardware: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(uniffi::Record)]
pub struct ChoiceRecord {
    pub id: String,
    pub label: String,
    pub description: String,
}

#[derive(uniffi::Record)]
pub struct OptionGroupRecord {
    pub field: String,
    pub title: String,
    pub choices: Vec<ChoiceRecord>,
}

/// One ABI handle finish as the app's picker shows it: a family and size (the article's model)
/// in one finish, with its SKU, list price and measured colour.
#[derive(uniffi::Record)]
pub struct HandleRecord {
    /// Hardware-catalog id, the value the job's `handle_style` takes.
    pub id: String,
    pub family: String,
    /// The finish's name ("Brushed Brass"; "(colour to verify)" marks one we could not measure).
    pub variant: String,
    /// The model's article, naming `vendor-cad/abi/<article>.stl`.
    pub article: String,
    /// ABI's named overall length (mm), or a knob's diameter.
    pub length: f64,
    /// The span of the screw pattern (mm); 0 for a single screw.
    pub centres: f64,
    /// How many screws it takes.
    pub screws: u32,
    pub knob: bool,
    /// It sits over the front's edge, not on its face.
    pub edge_mounted: bool,
    pub sku: u32,
    /// ABI's list price in AUD; 0 where the product page printed none.
    pub price_aud: f64,
    /// The finish's measured colour `#RRGGBB`, or empty where it is still to verify.
    pub colour: String,
}

/// Every ABI handle finish in the bundled catalog, sorted by family and size, for the picker.
#[uniffi::export]
pub fn abi_handles() -> Vec<HandleRecord> {
    let mut out: Vec<HandleRecord> = cabinet_core::hardware::items()
        .iter()
        .filter(|h| h.id.starts_with("handle.abi."))
        .map(|h| HandleRecord {
            id: h.id.clone(),
            family: h.family.clone(),
            variant: h.variant.clone(),
            article: h.article.clone(),
            length: h.parameters.get("length").copied().unwrap_or(0.0),
            centres: h.parameters.get("centres").copied().unwrap_or(0.0),
            screws: h.drilling.len() as u32,
            knob: h.parameters.contains_key("knob"),
            edge_mounted: h.parameters.contains_key("edge_mount"),
            sku: h.parameters.get("sku").copied().unwrap_or(0.0) as u32,
            price_aud: h.parameters.get("price_aud").copied().unwrap_or(0.0),
            colour: h
                .parameters
                .get("finish_colour_rgb")
                .map(|c| format!("#{:06X}", *c as u32))
                .unwrap_or_default(),
        })
        .collect();
    out.sort_by(|a, b| {
        (&a.family, &a.variant)
            .cmp(&(&b.family, &b.variant))
            .then(a.length.total_cmp(&b.length))
    });
    out
}

#[derive(uniffi::Record)]
pub struct BoardRecord {
    pub id: String,
    pub brand: String,
    pub range: String,
    pub decor: String,
    pub finish: String,
    pub thickness: f64,
    pub substrate: String,
    pub sheets: Vec<String>,
    pub preview_colour: String,
    pub grained: bool,
    pub verified: bool,
    /// `melamine`, `lining`, `raw`... as the catalog names it.
    pub kind: String,
    /// A lining's routed profile: its shape (`batten`, `scallop`...), module and groove (mm);
    /// empty and 0 for other boards.
    pub profile_shape: String,
    pub profile_module: f64,
    pub profile_groove: f64,
    /// Its decor's picture in the decors folder, `<image>.jpg`; empty when the brand has none.
    pub image: String,
}

/// Handles as the viewport draws them (mm): a bar this square, standing this far off the front,
/// running this far past its end holes.
const HANDLE_BAR: f64 = 12.0;
const HANDLE_STANDOFF: f64 = 30.0;
const HANDLE_END: f64 = 15.0;
/// An edge pull as the viewport draws it until it has a model (WF-7): a lip this long on the
/// gripping edge, this far down the face and this proud of it.
const EDGE_PULL: (f64, f64, f64) = (150.0, 25.0, 3.0);

/// A tiled field's spec as a panel's board: `tile:<tile colour>:<grout colour>:<w>:<h>:<grout>:<pattern>`.
fn tile_board(s: &cabinet_core::tiling::TileSpec) -> String {
    let pattern = if s.pattern == cabinet_core::tiling::TilePattern::Brick {
        "brick"
    } else {
        "stack"
    };
    format!(
        "tile:{}:{}:{}:{}:{}:{pattern}",
        s.colour, s.grout_colour, s.tile_width, s.tile_height, s.grout
    )
}

/// A strip's aluminium profile to choose from.
#[derive(uniffi::Record)]
pub struct LightProfileRecord {
    pub id: String,
    pub article: String,
    pub name: String,
    pub variant: String,
    pub surface: bool,
    pub width: f64,
    pub depth: f64,
}

/// The catalog's light profiles.
#[uniffi::export]
pub fn light_profiles() -> Vec<LightProfileRecord> {
    cabinet_core::hardware::items()
        .iter()
        .filter(|i| i.id.starts_with("hafele.loox5.profile."))
        .map(|i| LightProfileRecord {
            id: i.id.clone(),
            article: i.article.clone(),
            name: i.family.clone(),
            variant: i.variant.clone(),
            surface: i.param("surface").unwrap_or(1.0) == 1.0,
            width: i.param("width").unwrap_or(0.0),
            depth: i.param("model_z_max").unwrap_or(0.0) - i.param("model_z_min").unwrap_or(0.0),
        })
        .collect()
}

/// One tile on a field, for the viewport's picture of it.
#[derive(uniffi::Record)]
pub struct TileRectRecord {
    pub x: f64,
    pub z: f64,
    pub width: f64,
    pub height: f64,
}

/// The tiles of a field drawn from its panel's board, whole and cut, from its bottom left corner.
#[uniffi::export]
pub fn tile_rects(board: String, width: f64, height: f64) -> Vec<TileRectRecord> {
    let f: Vec<&str> = board.split(':').collect();
    let [_, colour, grout_colour, w, h, g, pattern] = f[..] else {
        return Vec::new();
    };
    let spec = cabinet_core::tiling::TileSpec {
        tile_width: w.parse().unwrap_or(0.0),
        tile_height: h.parse().unwrap_or(0.0),
        grout: g.parse().unwrap_or(0.0),
        pattern: if pattern == "brick" {
            cabinet_core::tiling::TilePattern::Brick
        } else {
            cabinet_core::tiling::TilePattern::Stack
        },
        colour: colour.into(),
        grout_colour: grout_colour.into(),
    };
    spec.layout(width, height)
        .into_iter()
        .map(|t| TileRectRecord {
            x: t.x,
            z: t.z,
            width: t.width,
            height: t.height,
        })
        .collect()
}

/// A job's items in the sidebar's order: cabinets (cabinet JSON) and the fillers and end panels
/// between them (run item JSON, `type` `filler` or `end_panel`). Cabinets named in `placed` keep
/// their own position; everything else is one run along X from the origin.
#[derive(uniffi::Record)]
pub struct JobItems {
    pub items_json: Vec<String>,
    pub placed: Vec<String>,
}

/// A cabinet, or a filler or end panel.
fn parse_item(json: &str) -> Result<RunItem, CoreError> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(invalid)?;
    match v.get("type").and_then(|t| t.as_str()) {
        Some(
            "filler" | "end_panel" | "benchtop" | "floating_shelf" | "moulding" | "walls" | "gap"
            | "splashback",
        ) => serde_json::from_value(v).map_err(invalid),
        _ => Ok(RunItem::Cabinet(Box::new(
            serde_json::from_value(v).map_err(invalid)?,
        ))),
    }
}

/// The id a run item's parts are named after.
fn item_id(item: &RunItem) -> &str {
    match item {
        RunItem::Cabinet(c) => &c.id,
        RunItem::Filler(f) => &f.id,
        RunItem::EndPanel(e) => &e.id,
        RunItem::Benchtop(b) => &b.id,
        RunItem::FloatingShelf(f) => &f.id,
        RunItem::Moulding(m) => &m.id,
        RunItem::Walls(w) => &w.id,
        RunItem::Gap(g) => &g.id,
        RunItem::Splashback(s) => &s.id,
    }
}

/// Every item built where the job puts it, in order, each with the cabinet it was built from (none
/// for fillers and end panels).
fn job_lists(job: &JobItems) -> Result<Vec<(PartList, Option<Cabinet>)>, CoreError> {
    let items = job
        .items_json
        .iter()
        .map(|j| parse_item(j))
        .collect::<Result<Vec<_>, _>>()?;
    let in_run: Vec<bool> = items
        .iter()
        .map(|i| !job.placed.iter().any(|p| p == item_id(i)))
        .collect();
    let run = laid_out(&Run {
        origin: Default::default(),
        items: items
            .iter()
            .zip(&in_run)
            .filter(|(_, r)| **r)
            .map(|(i, _)| i.clone())
            .collect(),
    });
    let mut built = if run.items.is_empty() {
        Vec::new()
    } else {
        build_run(&run).map_err(invalid)?
    }
    .into_iter()
    .zip(run.items);
    items
        .into_iter()
        .zip(in_run)
        .map(|(item, r)| {
            let (list, item) = if r {
                built.next().expect("one list per run item")
            } else {
                let RunItem::Cabinet(c) = &item else {
                    return Err(invalid("only cabinets can be placed"));
                };
                (build_cabinet(c).map_err(invalid)?, item)
            };
            let cab = match item {
                RunItem::Cabinet(c) => Some(*c),
                _ => None,
            };
            Ok((list, cab))
        })
        .collect()
}

/// A list's paints: its cabinet's, or the job's for an item with no standard of its own.
pub(crate) fn cab_paints(
    job: &std::collections::BTreeMap<String, cabinet_core::model::Paint>,
    own: Option<&std::collections::BTreeMap<String, cabinet_core::model::Paint>>,
) -> std::collections::BTreeMap<String, cabinet_core::model::Paint> {
    own.unwrap_or(job).clone()
}

/// The paints for a job's cabinets, for items with no standard of their own (an end panel, say):
/// the first cabinet's.
pub(crate) fn job_paints(
    lists: &[(PartList, Option<Cabinet>)],
) -> std::collections::BTreeMap<String, cabinet_core::model::Paint> {
    lists
        .iter()
        .find_map(|(_, c)| c.as_ref())
        .map(|c| c.standard.paints.clone())
        .unwrap_or_default()
}

/// A paint finish's roughness, from `catalog/paints/paints.json`. An unknown finish is mid sheen.
pub(crate) fn finish_roughness(catalog_dir: &Path, finish: &str) -> f64 {
    std::fs::read_to_string(catalog_dir.join("paints/paints.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v["finishes"]
                .as_array()?
                .iter()
                .find(|f| f["name"] == finish)?["roughness"]
                .as_f64()
        })
        .unwrap_or(0.45)
}

/// Smooth stone colour/PBR fallback for the engine's texture-free appearance interface.
pub(crate) fn slab_looks(catalog_dir: &Path) -> std::collections::BTreeMap<String, (String, f64)> {
    let Ok(cat) = cabinet_catalog::Catalog::load(catalog_dir) else {
        return Default::default();
    };
    cat.boards
        .iter()
        .filter(|b| b.kind == cabinet_catalog::BoardKind::SinteredStone)
        .map(|b| {
            (
                b.id.clone(),
                (
                    b.preview_colour.clone(),
                    if b.finish == "Suede" { 0.48 } else { 0.32 },
                ),
            )
        })
        .collect()
}

/// Each lining board's routed section, by board id. None without a catalog: boards stay flat.
pub(crate) fn lining_sections(
    catalog_dir: &Path,
) -> std::collections::BTreeMap<String, solidcraft_bridge::LiningSection> {
    let Ok(cat) = cabinet_catalog::Catalog::load(catalog_dir) else {
        return Default::default();
    };
    cat.boards
        .iter()
        .filter_map(|b| {
            let p = cat.profile_of(b)?;
            Some((
                b.id.clone(),
                solidcraft_bridge::LiningSection {
                    module: p.module,
                    points: p.section(),
                },
            ))
        })
        .collect()
}

/// The middle of the job across the room: an end panel's room side looks away from it.
pub(crate) fn run_centre(lists: &[(PartList, Option<Cabinet>)]) -> f64 {
    let xs = lists
        .iter()
        .flat_map(|(l, _)| &l.parts)
        .flat_map(|p| [p.bounds.min.x, p.bounds.max().x]);
    let (lo, hi) = xs.fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
    (lo + hi) / 2.0
}

/// One item's build, or why it does not build.
#[derive(uniffi::Record)]
pub struct ItemBuild {
    pub summary: Option<BuildSummary>,
    pub error: Option<String>,
}

/// Builds every item of the job. An item that does not build on its own reports its error and
/// stays out of the run, so the rest still lay out.
#[uniffi::export]
pub fn build_job(job: JobItems) -> Vec<ItemBuild> {
    let errors: Vec<Option<String>> = job
        .items_json
        .iter()
        .map(|j| match parse_item(j) {
            Ok(RunItem::Cabinet(c)) => build_cabinet(&c).err().map(|e| e.to_string()),
            Ok(_) => None,
            Err(e) => Some(e.to_string()),
        })
        .collect();
    let good = JobItems {
        items_json: job
            .items_json
            .iter()
            .zip(&errors)
            .filter(|(_, e)| e.is_none())
            .map(|(j, _)| j.clone())
            .collect(),
        placed: job.placed.clone(),
    };
    let mut lists = match job_lists(&good) {
        Ok(l) => l.into_iter().map(|(l, _)| Ok(l)).collect::<Vec<_>>(),
        Err(e) => vec![Err(e.to_string()); good.items_json.len()],
    }
    .into_iter();
    errors
        .into_iter()
        .map(|e| match e {
            Some(error) => ItemBuild {
                summary: None,
                error: Some(error),
            },
            None => match lists.next().expect("one list per good item") {
                Ok(list) => ItemBuild {
                    summary: Some(summary(list)),
                    error: None,
                },
                Err(error) => ItemBuild {
                    summary: None,
                    error: Some(error),
                },
            },
        })
        .collect()
}

#[uniffi::export]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Cabinet kinds as ids (`base`, `wall`, ...).
#[uniffi::export]
pub fn cabinet_kinds() -> Vec<String> {
    CabinetKind::ALL
        .iter()
        .map(|k| {
            serde_json::to_value(k)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default()
        })
        .collect()
}

/// A new cabinet of `kind` as JSON, with the kind's usual size and the default standard.
#[uniffi::export]
pub fn new_cabinet(id: String, kind: String) -> Result<String, CoreError> {
    let kind: CabinetKind =
        serde_json::from_value(serde_json::Value::String(kind)).map_err(invalid)?;
    serde_json::to_string(&Cabinet::new(id, kind).sectioned()).map_err(invalid)
}

/// A cabinet's JSON with its fronts as sections, the only form the app edits. Anything that is not
/// a cabinet (a filler, say) comes back as it was.
#[uniffi::export]
pub fn sectioned_cabinet(json: String) -> String {
    serde_json::from_str::<Cabinet>(&json)
        .ok()
        .and_then(|c| serde_json::to_string(&c.sectioned()).ok())
        .unwrap_or(json)
}

/// The sections' resolved sizes (mm), for drawing and moving their splits.
#[derive(uniffi::Record)]
pub struct SectionSplits {
    pub width_total: f64,
    pub height_total: f64,
    pub gap: f64,
    pub row_gap: f64,
    pub widths: Vec<f64>,
    pub heights: Vec<Vec<f64>>,
    /// Added to a bottom section's height to give its height from the floor.
    pub floor: f64,
}

#[uniffi::export]
pub fn section_splits(json: String) -> Option<SectionSplits> {
    let cab = serde_json::from_str::<Cabinet>(&json).ok()?;
    let l = cabinet_core::splits::layout(&cab)?;
    Some(SectionSplits {
        floor: cabinet_core::splits::floor_allowance(&cab),
        width_total: l.width_total,
        height_total: l.height_total,
        gap: l.gap,
        row_gap: l.row_gap,
        widths: l.widths,
        heights: l.heights,
    })
}

/// Where a split snaps while dragged. `others`: the same kind of line in other columns.
#[uniffi::export]
pub fn section_split_snaps(sizes: Vec<f64>, line: u32, gap: f64, others: Vec<f64>) -> Vec<f64> {
    cabinet_core::splits::snaps(&sizes, line as usize, gap, &others)
}

/// The cabinet with a split moved: between columns with `column` nil, else between rows `line`
/// and `line + 1` of that column.
#[uniffi::export]
pub fn move_section_split(json: String, column: Option<u32>, line: u32, position: f64) -> String {
    let Ok(mut cab) = serde_json::from_str::<Cabinet>(&json) else {
        return json;
    };
    cabinet_core::splits::move_split(
        &mut cab,
        column.map(|c| c as usize),
        line as usize,
        position,
    );
    serde_json::to_string(&cab).unwrap_or(json)
}

/// Sets one field of the cabinet's construction standard to a picker choice id.
#[uniffi::export]
pub fn set_standard_option(
    cabinet_json: String,
    field: String,
    choice: String,
) -> Result<String, CoreError> {
    let mut v: serde_json::Value = serde_json::from_str(&cabinet_json).map_err(invalid)?;
    v["standard"][&field] = serde_json::Value::String(choice);
    let cab: Cabinet = serde_json::from_value(v).map_err(invalid)?;
    serde_json::to_string(&cab).map_err(invalid)
}

/// Uses catalog board `board_id` for the cabinet's `slot` (carcass, front, back); the slot's
/// thickness becomes the board's.
#[uniffi::export]
pub fn assign_board(
    cabinet_json: String,
    slot: String,
    board_id: String,
    catalog_dir: String,
) -> Result<String, CoreError> {
    let mut cab = parse(&cabinet_json)?;
    let slot: BoardSlot =
        serde_json::from_value(serde_json::Value::String(slot)).map_err(invalid)?;
    let cat =
        cabinet_catalog::Catalog::load(std::path::Path::new(&catalog_dir)).map_err(invalid)?;
    let board = cat
        .board(&board_id)
        .ok_or_else(|| invalid(format!("no board {board_id} in the catalog")))?;
    cab.standard.set_board(slot, &board.id, board.thickness);
    // Lift systems weigh fronts by their core (Blum's reference densities).
    if slot == BoardSlot::Front {
        use cabinet_catalog::Substrate;
        match board.substrate {
            Substrate::Mdf | Substrate::MoistureResistantMdf => {
                cab.standard.front_core = cabinet_core::model::FrontCore::Mdf
            }
            Substrate::Particleboard | Substrate::MoistureResistantParticleboard => {
                cab.standard.front_core = cabinet_core::model::FrontCore::Chipboard
            }
            _ => {}
        }
    }
    serde_json::to_string(&cab).map_err(invalid)
}

/// A job as the app holds it: the project standard and every cabinet with its standard resolved.
#[derive(uniffi::Record)]
pub struct ProjectRecord {
    pub name: String,
    pub standard_json: String,
    /// Cabinets (cabinet JSON) and fillers and end panels (run item JSON), in the job's order.
    pub items_json: Vec<String>,
    /// Ids of cabinets kept where they were drawn in SolidCraft.
    pub placed: Vec<String>,
    /// The job's sink and cooktop templates (a JSON array of `Appliance`); our starting library
    /// when the file has none.
    pub appliances_json: String,
}

/// The job file: `standard_json` once, each cabinet with only the fields it overrides.
#[uniffi::export]
pub fn project_json(
    name: String,
    standard_json: String,
    items_json: Vec<String>,
    placed: Vec<String>,
    appliances_json: String,
) -> Result<String, CoreError> {
    let appliances: Vec<cabinet_core::run::Appliance> = if appliances_json.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&appliances_json).map_err(invalid)?
    };
    let standard: ConstructionStandard = serde_json::from_str(&standard_json).map_err(invalid)?;
    let mut cabinets = Vec::new();
    let mut pieces = Vec::new();
    for (index, j) in items_json.iter().enumerate() {
        match parse_item(j)? {
            RunItem::Cabinet(c) => cabinets.push(*c),
            item => pieces.push(Piece { index, item }),
        }
    }
    let mut p = Project::new(name, standard, &cabinets).map_err(invalid)?;
    p.placed = placed;
    p.pieces = pieces;
    p.appliances = appliances;
    serde_json::to_string_pretty(&p).map_err(invalid)
}

/// Reads a job file written by [`project_json`].
#[uniffi::export]
pub fn open_project(json: String) -> Result<ProjectRecord, CoreError> {
    let p: Project = serde_json::from_str(&json).map_err(invalid)?;
    let default_appliances = cabinet_core::run::Appliance::defaults();
    let mut items_json: Vec<String> = p
        .resolved()
        .map_err(invalid)?
        .iter()
        .map(|c| serde_json::to_string(&c.clone().sectioned()).map_err(invalid))
        .collect::<Result<_, _>>()?;
    for piece in &p.pieces {
        let at = piece.index.min(items_json.len());
        items_json.insert(at, serde_json::to_string(&piece.item).map_err(invalid)?);
    }
    Ok(ProjectRecord {
        name: p.name,
        standard_json: serde_json::to_string(&p.standard).map_err(invalid)?,
        items_json,
        placed: p.placed,
        appliances_json: serde_json::to_string(if p.appliances.is_empty() {
            &default_appliances
        } else {
            &p.appliances
        })
        .map_err(invalid)?,
    })
}

/// The benchtop materials in the catalog, one per family, for the material picker (BENCH-7):
/// id (`natural-stone`), name, and the thicknesses it has rules for.
#[uniffi::export]
pub fn benchtop_materials() -> Vec<ChoiceRecord> {
    let mut out: Vec<ChoiceRecord> = Vec::new();
    for i in cabinet_core::hardware::items()
        .iter()
        .filter(|i| i.id.starts_with("benchtop-material."))
    {
        let family = i.id.split('.').nth(1).unwrap_or_default().to_string();
        match out.iter_mut().find(|c| c.id == family) {
            Some(c) => c.description = format!("{}, {}", c.description, i.variant),
            None => out.push(ChoiceRecord {
                id: family,
                label: i.family.clone(),
                description: i.variant.clone(),
            }),
        }
    }
    out
}

/// One of a benchtop's material rules as it applies (BENCH-7): the catalog's value, or the
/// benchtop's own where it changed it.
#[derive(uniffi::Record)]
pub struct MaterialRuleRecord {
    /// The parameter (`unsupported_overhang`).
    pub field: String,
    pub label: String,
    pub value: f64,
    /// The material's own value, which an override equal to it gives back.
    pub material_value: f64,
    pub overridden: bool,
}

/// The rules for a benchtop item (its JSON), and which of them it overrides; empty for an
/// unknown material.
#[uniffi::export]
pub fn benchtop_rules(item_json: String) -> Result<Vec<MaterialRuleRecord>, CoreError> {
    let RunItem::Benchtop(b) = parse_item(&item_json)? else {
        return Err(invalid("not a benchtop"));
    };
    let Ok(r) = b.rules() else {
        return Ok(Vec::new());
    };
    let mut plain = b.clone();
    plain.material_rules.clear();
    let Ok(m) = plain.rules() else {
        return Ok(Vec::new());
    };
    let rows = [
        (
            "unsupported_overhang",
            "Unsupported overhang",
            r.unsupported_overhang,
            m.unsupported_overhang,
        ),
        (
            "substrate_overhang",
            "With a substrate to",
            r.substrate_overhang,
            m.substrate_overhang,
        ),
        (
            "support_spacing",
            "Supports apart",
            r.support_spacing,
            m.support_spacing,
        ),
        (
            "front_clearance",
            "Cut-out from front",
            r.front_clearance,
            m.front_clearance,
        ),
        (
            "rear_clearance",
            "Cut-out from rear",
            r.rear_clearance,
            m.rear_clearance,
        ),
        (
            "tap_clearance",
            "Sink to tap hole",
            r.tap_clearance,
            m.tap_clearance,
        ),
        (
            "electrical_edge",
            "Power point from edge",
            r.electrical_edge,
            m.electrical_edge,
        ),
    ];
    Ok(rows
        .into_iter()
        .map(|(field, label, value, material_value)| MaterialRuleRecord {
            field: field.into(),
            label: label.into(),
            value,
            material_value,
            overridden: b.material_rules.contains_key(field),
        })
        .collect())
}

/// The power point plates in the catalog, for the splashback's plate picker (BENCH-8): id,
/// name, and the plate and cut-out sizes.
#[uniffi::export]
pub fn power_point_plates() -> Vec<ChoiceRecord> {
    cabinet_core::hardware::items()
        .iter()
        .filter(|i| i.param("cutout_width").is_ok() && i.param("plate_width").is_ok())
        .map(|i| {
            let p = |n: &str| i.param(n).unwrap_or_default();
            ChoiceRecord {
                id: i.id.clone(),
                label: format!("{} {}", i.family, i.article),
                description: format!(
                    "{}; plate {:.0} × {:.0}, cut-out {:.0} × {:.0}",
                    i.variant,
                    p("plate_width"),
                    p("plate_height"),
                    p("cutout_width"),
                    p("cutout_height")
                ),
            }
        })
        .collect()
}

/// Our starting sink and cooktop templates, as a JSON array of `Appliance`.
#[uniffi::export]
pub fn default_appliances_json() -> String {
    serde_json::to_string(&cabinet_core::run::Appliance::defaults()).unwrap_or_else(|_| "[]".into())
}

/// A material pack as installed (docs/material-packs.md).
#[derive(uniffi::Record)]
pub struct InstalledPack {
    pub id: String,
    pub name: String,
    pub version: String,
    pub images: u32,
}

impl From<cabinet_catalog::packs::Installed> for InstalledPack {
    fn from(p: cabinet_catalog::packs::Installed) -> Self {
        Self {
            id: p.id,
            name: p.name,
            version: p.version,
            images: p.images as u32,
        }
    }
}

/// Checks a material pack and installs it into `app_dir` (`.../Application Support/CabinetStudio`):
/// nothing is written unless the whole pack is sound.
#[uniffi::export]
pub fn install_material_pack(
    zip_path: String,
    app_dir: String,
) -> Result<InstalledPack, CoreError> {
    cabinet_catalog::packs::install_pack(Path::new(&zip_path), Path::new(&app_dir))
        .map(Into::into)
        .map_err(invalid)
}

/// The material packs installed in `app_dir`.
#[uniffi::export]
pub fn installed_material_packs(app_dir: String) -> Vec<InstalledPack> {
    cabinet_catalog::packs::installed(Path::new(&app_dir))
        .into_values()
        .map(Into::into)
        .collect()
}

/// The catalog's sinks (BENCH-15a), as appliances a cut-out can be: each names its product, which
/// sizes its cut-out and draws it.
#[uniffi::export]
pub fn catalog_sinks_json() -> String {
    serde_json::to_string(&cabinet_core::run::Appliance::catalog_sinks())
        .unwrap_or_else(|_| "[]".into())
}

/// The catalog's sink taps (BENCH-15e) for the tap picker: id, name, and what the picker shows.
#[uniffi::export]
pub fn catalog_taps_json() -> String {
    let taps: Vec<serde_json::Value> = cabinet_core::hardware::items()
        .iter()
        .filter(|h| h.kind == cabinet_catalog::HardwareKind::Tap)
        .map(|h| {
            let p = |k: &str| h.param(k).ok();
            serde_json::json!({
                "id": h.id, "name": format!("{} {}", h.brand, h.variant),
                "height": p("height"), "reach": p("reach"), "hole": p("hole_diameter"),
                "max_top": p("max_benchtop_thickness"),
            })
        })
        .collect();
    serde_json::to_string(&taps).unwrap_or_else(|_| "[]".into())
}

#[uniffi::export]
pub fn build(cabinet_json: String) -> Result<BuildSummary, CoreError> {
    let cab = parse(&cabinet_json)?;
    Ok(summary(build_cabinet(&cab).map_err(invalid)?))
}

/// A rounded or bevelled edge as corner cuts the view clips the part with, in the mitres' layout
/// (box, then the corner it takes off): a bevel is one; a round is a fan of cuts tangent to its
/// arc, more for a bigger radius. `edge` is a point on the edge: inside the part along the edge,
/// on a face in the other two axes. Thickness-edge finishes and rounded plan corners both use it.
fn edge_finish_cuts(
    part: cabinet_core::geom::Aabb,
    edge: cabinet_core::geom::Vec3,
    size: f64,
    bevel: bool,
) -> Vec<f64> {
    use cabinet_core::geom::Axis;
    let (lo, hi, eps) = (part.min, part.max(), 1e-6);
    let index = |a: Axis| Axis::ALL.iter().position(|&b| b == a).unwrap();
    let inside = |a: Axis| edge.get(a) > lo.get(a) + eps && edge.get(a) < hi.get(a) - eps;
    let Some(along) = Axis::ALL.into_iter().find(|&a| inside(a)) else {
        return Vec::new();
    };
    let cross: Vec<Axis> = Axis::ALL.into_iter().filter(|&a| a != along).collect();
    let inward = |a: Axis| {
        if (edge.get(a) - lo.get(a)).abs() < eps {
            1.0
        } else {
            -1.0
        }
    };
    // Legs along the two faces, for each cut.
    let legs: Vec<(f64, f64)> = if bevel {
        vec![(size, size)]
    } else {
        let n = (size / 6.0).round().clamp(5.0, 15.0) as usize;
        (1..=n)
            .map(|k| {
                let a = (k as f64 * 90.0 / (n + 1) as f64).to_radians();
                (
                    size * (1.0 - (1.0 - a.sin()) / a.cos()),
                    size * (1.0 - (1.0 - a.cos()) / a.sin()),
                )
            })
            .collect()
    };
    let mut out = Vec::new();
    for (u, w) in legs {
        let (mut min, mut max) = ([0.0; 3], [0.0; 3]);
        min[index(along)] = lo.get(along);
        max[index(along)] = hi.get(along);
        for (a, leg) in [(cross[0], u), (cross[1], w)] {
            let (x, y) = (edge.get(a), edge.get(a) + inward(a) * leg);
            min[index(a)] = x.min(y);
            max[index(a)] = x.max(y);
        }
        out.extend(min);
        out.extend(max);
        out.extend([edge.x, edge.y, edge.z]);
    }
    out
}

fn summary(list: PartList) -> BuildSummary {
    use cabinet_core::part::{BorePurpose, Operation};
    // A door, or a shaker door's members (`B01.Door1Stile1`...), by the door's name.
    let door_of = |p: &cabinet_core::Part| -> String {
        use cabinet_core::part::PartRole;
        match p.role {
            PartRole::FrameStile | PartRole::FrameRail | PartRole::FramePanel => p
                .name
                .trim_end_matches(char::is_numeric)
                .trim_end_matches(p.role.code())
                .to_string(),
            _ => p.name.clone(),
        }
    };
    let hinge = |door: &str| -> Option<(String, f64, f64)> {
        let members: Vec<&cabinet_core::Part> =
            list.parts.iter().filter(|q| door_of(q) == door).collect();
        let h = list.hardware.iter().find(|h| {
            h.item.starts_with("blum.clip-top") && members.iter().any(|m| m.name == h.part)
        })?;
        let lo = members
            .iter()
            .map(|m| m.bounds.min.x)
            .fold(f64::MAX, f64::min);
        let hi = members
            .iter()
            .map(|m| m.bounds.max().x)
            .fold(f64::MIN, f64::max);
        let front = members
            .iter()
            .map(|m| m.bounds.min.y)
            .fold(f64::MAX, f64::min);
        Some(if h.at.x < (lo + hi) / 2.0 {
            ("left".into(), lo, front)
        } else {
            ("right".into(), hi, front)
        })
    };
    // A groove along a whole edge: right through the part along one axis, and reaching a face
    // on each of the other two (so the part is left as two boxes).
    use cabinet_core::geom::Axis;
    let rebate = |p: &cabinet_core::Part| {
        list.operations.iter().find_map(|o| match o {
            // A sharknose bevel's box is the corner it cuts: `bevel` tells the view to keep the
            // slope inside it.
            Operation::Groove { part, bounds } | Operation::Chamfer { part, bounds, .. }
                if *part == p.name =>
            {
                let (b, q) = (bounds, p.bounds);
                let eps = 1e-6;
                let spans = |a: Axis| {
                    b.min.get(a) <= q.min.get(a) + eps && b.max().get(a) >= q.max().get(a) - eps
                };
                // At one face and short of the other.
                let edge = |a: Axis| {
                    let (lo, hi) = (
                        (b.min.get(a) - q.min.get(a)).abs() < eps,
                        (b.max().get(a) - q.max().get(a)).abs() < eps,
                    );
                    lo != hi
                };
                let along = Axis::ALL.iter().filter(|&&a| spans(a)).count();
                let edges = Axis::ALL.iter().filter(|&&a| !spans(a) && edge(a)).count();
                (along == 1 && edges == 2)
                    .then(|| vec![b.min.x, b.min.y, b.min.z, b.max().x, b.max().y, b.max().z])
            }
            _ => None,
        })
    };
    let mut panels: Vec<PanelBox> = list
        .parts
        .iter()
        .map(|p| {
            let (hinged, hinge_x, hinge_y) = hinge(&door_of(p)).unwrap_or_default();
            let shown = list.visible_bounds(p);
            PanelBox {
                // Support clearances, and the holes cut through a top or a splashback (sinks,
                // cooktops, niches, power points), square-cornered.
                voids: if matches!(
                    p.role,
                    cabinet_core::part::PartRole::BenchtopSupport
                        | cabinet_core::part::PartRole::EdgeBand
                        | cabinet_core::part::PartRole::Benchtop
                        | cabinet_core::part::PartRole::Splashback
                ) {
                    list.operations
                        .iter()
                        .filter_map(|op| match op {
                            Operation::Groove { part, bounds }
                            | Operation::Cutout { part, bounds, .. }
                                if part == &p.name =>
                            {
                                Some(vec![
                                    bounds.min.x,
                                    bounds.min.y,
                                    bounds.min.z,
                                    bounds.max().x,
                                    bounds.max().y,
                                    bounds.max().z,
                                ])
                            }
                            _ => None,
                        })
                        .flatten()
                        .collect()
                } else {
                    Vec::new()
                },
                mitres: if p.role == cabinet_core::part::PartRole::Benchtop {
                    list.operations
                        .iter()
                        .filter_map(|op| match op {
                            Operation::Chamfer { part, at, bounds } if *part == p.name => {
                                Some(vec![
                                    bounds.min.x,
                                    bounds.min.y,
                                    bounds.min.z,
                                    bounds.max().x,
                                    bounds.max().y,
                                    bounds.max().z,
                                    at.x,
                                    at.y,
                                    at.z,
                                ])
                            }
                            Operation::EdgeFinish {
                                part,
                                edges,
                                size,
                                bevel,
                            } if *part == p.name => Some(
                                edges
                                    .iter()
                                    .flat_map(|e| edge_finish_cuts(p.bounds, *e, *size, *bevel))
                                    .collect(),
                            ),
                            Operation::Round { part, at, radius } if *part == p.name => {
                                Some(edge_finish_cuts(p.bounds, *at, *radius, false))
                            }
                            _ => None,
                        })
                        .flatten()
                        .collect()
                } else {
                    Vec::new()
                },
                name: p.name.clone(),
                role: p.role.label().to_string(),
                x: shown.min.x,
                y: shown.min.y,
                z: shown.min.z,
                width: shown.size.x,
                depth: shown.size.y,
                height: shown.size.z,
                is_front: p.role.is_front(),
                hinged,
                hinge_x,
                hinge_y,
                slides: false,
                arch: list
                    .operations
                    .iter()
                    .find_map(|o| match o {
                        Operation::Arch {
                            part,
                            centre,
                            radius,
                        } if *part == p.name => Some(vec![centre.x, centre.z, *radius]),
                        _ => None,
                    })
                    .unwrap_or_default(),
                // A framed door's panel with no board of its own looks like its frame.
                board: if p.board.is_empty() && p.role == cabinet_core::part::PartRole::FramePanel {
                    list.by_role(cabinet_core::part::PartRole::FrameStile)
                        .next()
                        .map_or_else(String::new, |stile| stile.board.clone())
                } else {
                    p.board.clone()
                },
                grain: p
                    .grain_axis
                    .map(|a| format!("{a:?}").to_lowercase())
                    .unwrap_or_default(),
                rebate: rebate(p).unwrap_or_default(),
                bevel: list
                    .operations
                    .iter()
                    .find_map(|o| match o {
                        Operation::Chamfer { part, at, .. } if *part == p.name => {
                            Some(vec![at.x, at.y, at.z])
                        }
                        _ => None,
                    })
                    .unwrap_or_default(),
                openings: if p.role == cabinet_core::part::PartRole::DrawerFrame {
                    list.operations
                        .iter()
                        .filter_map(|o| match o {
                            Operation::Cutout { part, bounds, .. } if *part == p.name => {
                                Some([bounds.min.x, bounds.min.z, bounds.max().x, bounds.max().z])
                            }
                            _ => None,
                        })
                        .flatten()
                        .collect()
                } else {
                    Vec::new()
                },
                tilt: list
                    .tilts
                    .get(&p.name)
                    .map(|t| vec![t.degrees, t.pivot_y, t.pivot_z])
                    .unwrap_or_default(),
                mesh: String::new(),
                mesh_transform: Vec::new(),
            }
        })
        .collect();
    let biscuits = list
        .operations
        .iter()
        .filter(|o| matches!(o, Operation::BiscuitSlot { .. }))
        .count() as u32;
    let screws = list
        .operations
        .iter()
        .filter(|o| {
            matches!(
                o,
                Operation::Bore {
                    purpose: BorePurpose::Screw,
                    ..
                }
            )
        })
        .count() as u32;
    // Handles, from their screw holes: a bar standing off the front face (a knob a square),
    // swinging or sliding with their front. An ABI finish with a measured colour is that colour;
    // the generic finishes stay named, which the viewport already paints. An ABI handle also
    // carries its model's placement (model mm → cabinet mm), taken from the same cad placement
    // SolidCraft's own insert uses.
    let placements = cad_placements(&list);
    let finish = list
        .hardware
        .iter()
        .find(|h| h.item.starts_with("handle."))
        .map(|h| {
            if let Ok(item) = cabinet_core::hardware::item(&h.item)
                && let Some(rgb) = item.parameters.get("finish_colour_rgb")
            {
                // A stone, timber or painted finish is not bare metal, so it must not shine.
                let matte = item.parameters.contains_key("matte");
                return format!("#{:06X}{}", *rgb as u32, if matte { " matte" } else { "" });
            }
            h.description
                .rsplit(", ")
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default();
    // A framed front's holes may fall in different members: one handle per front.
    let mut handled = std::collections::BTreeSet::new();
    for p in &list.parts {
        let family = cabinet_core::part::front_base(&p.name);
        let holes: Vec<_> = list
            .operations
            .iter()
            .filter_map(|o| match o {
                Operation::Bore {
                    part,
                    at,
                    direction,
                    depth,
                    purpose: BorePurpose::HandleScrew,
                    ..
                } if cabinet_core::part::front_base(part) == family => {
                    Some((*at, *direction, part.clone()))
                }
                _ => None,
            })
            .collect();
        let Some((first, dir, hole_part)) = holes.first() else {
            continue;
        };
        if !handled.insert(family.to_string()) {
            continue;
        }
        let (first, dir) = (*first, *dir);
        let last = holes.last().unwrap().0;
        let sign = if dir.positive { 1.0 } else { -1.0 };
        // The front face, and outwards from it.
        let face = list.part(hole_part).map_or(first.get(dir.axis), |q| {
            if dir.positive {
                q.bounds.max().get(dir.axis)
            } else {
                q.bounds.min.get(dir.axis)
            }
        });
        let (lo, hi) = (
            cabinet_core::geom::Vec3::new(
                first.x.min(last.x),
                first.y.min(last.y),
                first.z.min(last.z),
            ),
            cabinet_core::geom::Vec3::new(
                first.x.max(last.x),
                first.y.max(last.y),
                first.z.max(last.z),
            ),
        );
        let reach = |v: f64, axis| {
            if axis == dir.axis {
                (
                    face.min(face + sign * HANDLE_STANDOFF),
                    face.max(face + sign * HANDLE_STANDOFF),
                )
            } else {
                (v - HANDLE_BAR / 2.0, v + HANDLE_BAR / 2.0)
            }
        };
        use cabinet_core::geom::Axis;
        let span = |a: Axis| {
            let (l, h) = (lo.get(a), hi.get(a));
            if a == dir.axis {
                reach(l, a)
            } else if h - l > 1.0 {
                (l - HANDLE_END, h + HANDLE_END)
            } else {
                reach(l, a)
            }
        };
        let (x, y, z) = (span(Axis::X), span(Axis::Y), span(Axis::Z));
        // The model placement whose origin is this handle's face point: the midpoint of its
        // screw holes on the front face (the cad handle frame is built from the same holes, so
        // they agree to a rounding).
        let mut on_face = cabinet_core::geom::Vec3::new(
            (first.x + last.x) / 2.0,
            (first.y + last.y) / 2.0,
            (first.z + last.z) / 2.0,
        );
        on_face = on_face.with(dir.axis, face);
        let (mesh, mesh_transform) = placements
            .iter()
            .find(|c| {
                c.item.starts_with("handle.abi.")
                    && (c.origin.x - on_face.x).abs() < 1.0
                    && (c.origin.y - on_face.y).abs() < 1.0
                    && (c.origin.z - on_face.z).abs() < 1.0
            })
            .map(|c| {
                (
                    c.article.clone(),
                    cabinet_core::cad::transform(c, false, 0.0).to_vec(),
                )
            })
            .unwrap_or_default();
        let front = panels.iter().find(|b| b.name == p.name);
        let (hinged, hinge_x, hinge_y) = front
            .map(|b| (b.hinged.clone(), b.hinge_x, b.hinge_y))
            .unwrap_or_default();
        let on_drawer = family.contains(cabinet_core::part::PartRole::DrawerFront.code());
        panels.push(PanelBox {
            mitres: Vec::new(),
            voids: Vec::new(),
            name: format!("{family}.Handle"),
            role: if on_drawer { "Drawer handle" } else { "Handle" }.into(),
            x: x.0,
            y: y.0,
            z: z.0,
            width: x.1 - x.0,
            depth: y.1 - y.0,
            height: z.1 - z.0,
            is_front: false,
            hinged,
            hinge_x,
            hinge_y,
            slides: false,
            arch: Vec::new(),
            board: format!("handle:{finish}"),
            grain: String::new(),
            rebate: Vec::new(),
            bevel: Vec::new(),
            openings: Vec::new(),
            tilt: Vec::new(),
            mesh,
            mesh_transform,
        });
    }
    // Tiled stretches of wall: the viewport draws their joints from the board's spec.
    for f in &list.tile_fields {
        panels.push(PanelBox {
            mitres: Vec::new(),
            voids: Vec::new(),
            name: f.name.clone(),
            role: if f.spec.is_sheet() {
                "Splashback"
            } else {
                "Tiles"
            }
            .into(),
            x: f.bounds.min.x,
            y: f.bounds.min.y,
            z: f.bounds.min.z,
            width: f.bounds.size.x,
            depth: f.bounds.size.y,
            height: f.bounds.size.z,
            is_front: false,
            hinged: String::new(),
            hinge_x: 0.0,
            hinge_y: 0.0,
            slides: false,
            arch: Vec::new(),
            board: tile_board(&f.spec),
            grain: String::new(),
            rebate: Vec::new(),
            bevel: Vec::new(),
            openings: Vec::new(),
            tilt: Vec::new(),
            mesh: String::new(),
            mesh_transform: Vec::new(),
        });
    }
    // Edge pulls have no screw holes: a lip centred on the gripping edge the core places them
    // on, the top or a wall door's bottom.
    // An ABI pull over the edge, its own model; its box only answers the pointer.
    for h in list.hardware.iter() {
        let Ok(item) = cabinet_core::hardware::item(&h.item) else {
            continue;
        };
        if !item.parameters.contains_key("edge_mount") {
            continue;
        }
        let Some(p) = list.part(&h.part) else {
            continue;
        };
        let Some(c) = placements.iter().find(|c| {
            c.item == h.item
                && (c.origin.x - h.at.x).abs() < 1.0
                && (c.origin.z - h.at.z).abs() < 1.0
        }) else {
            continue;
        };
        let front = panels.iter().find(|b| b.name == p.name);
        let (hinged, hinge_x, hinge_y) = front
            .map(|b| (b.hinged.clone(), b.hinge_x, b.hinge_y))
            .unwrap_or_default();
        let length = item.parameters.get("length").copied().unwrap_or(100.0);
        let depth = item.parameters.get("projection").copied().unwrap_or(36.0);
        let high = item.parameters.get("leg_height").copied().unwrap_or(18.0);
        let on_drawer = p.role == cabinet_core::part::PartRole::DrawerFront;
        panels.push(PanelBox {
            mitres: Vec::new(),
            voids: Vec::new(),
            name: format!("{}.Handle", p.name),
            role: if on_drawer { "Drawer handle" } else { "Handle" }.into(),
            x: h.at.x - length / 2.0,
            y: h.at.y - depth,
            z: h.at.z - high / 2.0,
            width: length,
            depth,
            height: high,
            is_front: false,
            hinged,
            hinge_x,
            hinge_y,
            slides: false,
            arch: Vec::new(),
            board: format!("handle:{finish}"),
            grain: String::new(),
            rebate: Vec::new(),
            bevel: Vec::new(),
            openings: Vec::new(),
            tilt: Vec::new(),
            mesh: c.article.clone(),
            mesh_transform: cabinet_core::cad::transform(c, false, 0.0).to_vec(),
        });
    }
    for h in list
        .hardware
        .iter()
        .filter(|h| h.item == "handle.edge-pull")
    {
        let Some(p) = list.part(&h.part) else {
            continue;
        };
        let Some(front) = panels.iter().find(|b| b.name == p.name) else {
            continue;
        };
        use cabinet_core::geom::Axis;
        let (ta, b) = (p.thickness_axis, p.bounds);
        let wa = if ta == Axis::X { Axis::Y } else { Axis::X };
        let (len, drop, proud) = EDGE_PULL;
        // Across the thickness: the front face (the low side) and proud of it.
        let t = (b.min.get(ta) - proud, b.max().get(ta));
        let mid = b.min.get(wa) + b.size.get(wa) / 2.0;
        let half = len.min(b.size.get(wa) - 20.0) / 2.0;
        let w = (mid - half, mid + half);
        let z = if h.at.z <= b.min.z + 1e-6 {
            (b.min.z, b.min.z + drop)
        } else {
            (b.max().z - drop, b.max().z)
        };
        let lo = cabinet_core::geom::Vec3::new(0.0, 0.0, z.0)
            .with(wa, w.0)
            .with(ta, t.0);
        let hi = cabinet_core::geom::Vec3::new(0.0, 0.0, z.1)
            .with(wa, w.1)
            .with(ta, t.1);
        let (hinged, hinge_x, hinge_y) = (front.hinged.clone(), front.hinge_x, front.hinge_y);
        let on_drawer = p.role == cabinet_core::part::PartRole::DrawerFront;
        panels.push(PanelBox {
            mitres: Vec::new(),
            voids: Vec::new(),
            name: format!("{}.Handle", p.name),
            role: if on_drawer { "Drawer handle" } else { "Handle" }.into(),
            x: lo.x,
            y: lo.y,
            z: lo.z,
            width: hi.x - lo.x,
            depth: hi.y - lo.y,
            height: hi.z - lo.z,
            is_front: false,
            hinged,
            hinge_x,
            hinge_y,
            slides: false,
            arch: Vec::new(),
            board: format!("handle:{finish}"),
            grain: String::new(),
            rebate: Vec::new(),
            bevel: Vec::new(),
            openings: Vec::new(),
            tilt: Vec::new(),
            mesh: String::new(),
            mesh_transform: Vec::new(),
        });
    }
    for p in &mut panels {
        p.slides = match p.role.as_str() {
            "Drawer front" | "Drawer bottom" | "Drawer back" | "Drawer side"
            | "Drawer box front" | "Drawer handle" => true,
            "Frame stile" | "Frame rail" | "Frame panel" => {
                cabinet_core::part::drawer_number(&p.name).is_some()
            }
            _ => false,
        };
    }
    BuildSummary {
        panels,
        operations: list.operations.len() as u32,
        biscuits,
        screws,
        hardware: list
            .hardware
            .iter()
            // The description names the item; the catalog id is for the bill's Article column.
            .map(|h| {
                if h.description.is_empty() {
                    h.item.clone()
                } else {
                    h.description.clone()
                }
            })
            .collect(),
        warnings: list.warnings,
    }
}

#[uniffi::export]
pub fn option_groups() -> Vec<OptionGroupRecord> {
    cabinet_core::options::option_groups()
        .into_iter()
        .map(|g| OptionGroupRecord {
            field: g.field,
            title: g.title,
            choices: g
                .choices
                .into_iter()
                .map(|c| ChoiceRecord {
                    id: c.id,
                    label: c.label,
                    description: c.description,
                })
                .collect(),
        })
        .collect()
}

/// Whether the picker for `field` means anything for this cabinet's standard (a fixing's size
/// only with that fixing, handle pickers only with handles...).
#[uniffi::export]
pub fn option_applies(cabinet_json: String, field: String) -> bool {
    parse(&cabinet_json)
        .map(|c| cabinet_core::options::applies(&field, &c.standard))
        .unwrap_or(true)
}

/// The current choice of `field` in the cabinet's standard.
#[uniffi::export]
pub fn standard_option(cabinet_json: String, field: String) -> Result<String, CoreError> {
    let v: serde_json::Value = serde_json::from_str(&cabinet_json).map_err(invalid)?;
    Ok(v["standard"][&field]
        .as_str()
        .unwrap_or_default()
        .to_string())
}

#[uniffi::export]
pub fn cut_list_csv(job: JobItems) -> Result<String, CoreError> {
    let mut cut = job_cut_list(&job_lists(&job)?, &job.placed);
    for r in &mut cut.rows {
        r.board = board_label(&r.board);
    }
    Ok(to_csv(&cut))
}

/// Run pieces inherit the nearest run cabinet's standard, as they do for their board.
fn job_cut_list(built: &[(PartList, Option<Cabinet>)], placed: &[String]) -> CutList {
    let in_run = |list: &PartList| !placed.contains(&list.cabinet);
    let run_cabinets: Vec<_> = built
        .iter()
        .filter(|(list, _)| in_run(list))
        .enumerate()
        .filter_map(|(index, (_, cabinet))| {
            Some((index, cabinet.as_ref()?.standard.edge_band_thickness))
        })
        .collect();
    let mut run_index = 0usize;
    let lists = built.iter().map(|(list, cabinet)| {
        let tape = cabinet
            .as_ref()
            .map(|c| c.standard.edge_band_thickness)
            .unwrap_or_else(|| {
                run_cabinets
                    .iter()
                    .min_by_key(|(index, _)| index.abs_diff(run_index))
                    .map_or_else(
                        || ConstructionStandard::default().edge_band_thickness,
                        |(_, tape)| *tape,
                    )
            });
        if in_run(list) {
            run_index += 1;
        }
        (list, tape)
    });
    cut_list_with_tapes(lists, "Generic")
}

#[derive(uniffi::Record)]
pub struct CutRowRecord {
    pub cabinet: String,
    pub part: String,
    pub description: String,
    pub board: String,
    pub thickness: f64,
    pub length: f64,
    pub width: f64,
    pub cut_length: f64,
    pub cut_width: f64,
    /// Banded edges as text, for example "L1 L2 W1".
    pub edges: String,
    pub edge_metres: f64,
}

#[uniffi::export]
pub fn cut_list_rows(job: JobItems) -> Result<Vec<CutRowRecord>, CoreError> {
    Ok(job_cut_list(&job_lists(&job)?, &job.placed)
        .rows
        .into_iter()
        .map(|r| {
            let names = ["L1", "L2", "W1", "W2"];
            let edges = names
                .iter()
                .zip(r.edges)
                .filter(|(_, on)| *on)
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()
                .join(" ");
            CutRowRecord {
                edge_metres: if r.templated { 0.0 } else { r.edge_metres() },
                cabinet: r.cabinet,
                part: r.part,
                description: r.description,
                board: board_label(&r.board),
                thickness: r.thickness,
                length: r.length,
                width: r.width,
                cut_length: r.cut_length,
                cut_width: r.cut_width,
                edges,
            }
        })
        .collect())
}

#[uniffi::export]
pub fn cut_sheet_svg(items: JobItems, part_name: String, job: String) -> Result<String, CoreError> {
    let list = job_lists(&items)?
        .into_iter()
        .map(|(l, _)| l)
        .find(|l| l.part(&part_name).is_some())
        .ok_or_else(|| invalid(format!("no part {part_name}")))?;
    let part = list
        .part(&part_name)
        .ok_or_else(|| invalid(format!("no part {part_name}")))?;
    Ok(cabinet_sheets::part_sheet(
        &list,
        part,
        &board_name(part),
        &job,
    ))
}

/// A 62 mm label per part, each with a QR code of the part's name.
#[uniffi::export]
pub fn part_labels_pdf(items: JobItems, job: String) -> Result<Vec<u8>, CoreError> {
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    Ok(cabinet_sheets::labels::labels_pdf(&lists, board_name, &job))
}

fn board_name(p: &cabinet_core::Part) -> String {
    if p.board.is_empty() {
        "Generic".to_string()
    } else {
        board_label(&p.board)
    }
}

/// Every part's cut sheet in one PDF, after a cover and an index.
#[uniffi::export]
pub fn cut_sheets_pdf(items: JobItems, job: String) -> Result<Vec<u8>, CoreError> {
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    Ok(cabinet_sheets::pdf::job_pdf(&lists, board_name, &job))
}

/// Each catalog board's name, by id, from the last catalog `load_boards` read: outputs show the owner
/// "EGGER Agave Green U645 ST9", not `egger.eurodekor-mf.u645-st9.18`. Ids stay the keys everywhere.
static BOARD_NAMES: std::sync::RwLock<Option<std::collections::HashMap<String, String>>> =
    std::sync::RwLock::new(None);

/// A board's name for people, or the id itself when the catalog has no such board.
fn board_label(id: &str) -> String {
    BOARD_NAMES
        .read()
        .ok()
        .and_then(|names| names.as_ref()?.get(id).cloned())
        .unwrap_or_else(|| id.to_string())
}

/// Copies of `lists` whose parts carry their boards' names, for drawings and sheets only.
fn named_lists(lists: &[PartList]) -> Vec<PartList> {
    let mut lists = lists.to_vec();
    for p in lists.iter_mut().flat_map(|l| l.parts.iter_mut()) {
        if !p.board.is_empty() {
            p.board = board_label(&p.board);
        }
    }
    lists
}

/// The usual Australian sheet for parts without a catalog board (mm).
const GENERIC_SHEET: (f64, f64) = (2400.0, 1200.0);

/// The job's parts nested on stock sheets for the panel saw (or a CNC router), on whichever of each board's catalog
/// sheet sizes uses least board; parts with no board go on 2400 × 1200 sheets.
fn job_nesting(
    items: &JobItems,
    catalog_dir: &str,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts: &[cabinet_core::nesting::Offcut],
) -> Result<
    (
        cabinet_core::nesting::Nesting,
        cabinet_core::nesting::Settings,
    ),
    CoreError,
> {
    use cabinet_core::nesting::{Settings, Stock, nest_with_offcuts};
    let cut = job_cut_list(&job_lists(items)?, &items.placed);
    let cat = cabinet_catalog::Catalog::load(std::path::Path::new(catalog_dir)).map_err(invalid)?;
    let settings = Settings {
        kerf,
        trim,
        router,
        ..Settings::default()
    };
    let nesting = nest_with_offcuts(
        &cut.rows,
        |board, _| match cat.board(board) {
            Some(b) => b
                .sheets
                .iter()
                .map(|s| Stock {
                    length: s.length,
                    width: s.width,
                    grained: b.grained,
                })
                .collect(),
            None => vec![Stock {
                length: GENERIC_SHEET.0,
                width: GENERIC_SHEET.1,
                grained: false,
            }],
        },
        offcuts,
        &settings,
    );
    Ok((nesting, settings))
}

/// Kept offcuts as the app stores them (a JSON array; empty text for none).
fn offcuts(json: &str) -> Result<Vec<cabinet_core::nesting::Offcut>, CoreError> {
    if json.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(json).map_err(invalid)
}

/// The offcuts to keep after cutting the job (as JSON): the kept ones it did not use and its
/// leftovers.
#[uniffi::export]
pub fn nesting_kept_offcuts(
    items: JobItems,
    catalog_dir: String,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: String,
) -> Result<String, CoreError> {
    let stored = offcuts(&offcuts_json)?;
    let (nesting, _) = job_nesting(&items, &catalog_dir, kerf, trim, router, &stored)?;
    serde_json::to_string(&cabinet_core::nesting::kept_offcuts(&nesting, &stored)).map_err(invalid)
}

/// The nesting as a PDF: a summary with the offcuts, then a page per sheet.
#[uniffi::export]
pub fn nesting_pdf(
    items: JobItems,
    catalog_dir: String,
    job: String,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: String,
) -> Result<Vec<u8>, CoreError> {
    let (nesting, settings) = job_nesting(
        &items,
        &catalog_dir,
        kerf,
        trim,
        router,
        &offcuts(&offcuts_json)?,
    )?;
    Ok(cabinet_sheets::nesting::nesting_pdf(
        &named_nesting(nesting),
        &job,
        &settings,
    ))
}

/// The same pages as SVG documents, for the app to show.
#[uniffi::export]
pub fn nesting_pages(
    items: JobItems,
    catalog_dir: String,
    job: String,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: String,
) -> Result<Vec<String>, CoreError> {
    let (nesting, settings) = job_nesting(
        &items,
        &catalog_dir,
        kerf,
        trim,
        router,
        &offcuts(&offcuts_json)?,
    )?;
    Ok(cabinet_sheets::nesting::nesting_svgs(
        &named_nesting(nesting),
        &job,
        &settings,
    ))
}

/// The nesting with each sheet's board by name, for showing.
fn named_nesting(mut nesting: cabinet_core::nesting::Nesting) -> cabinet_core::nesting::Nesting {
    for s in &mut nesting.sheets {
        s.board = board_label(&s.board);
    }
    nesting
}

/// One line of a quote.
#[derive(uniffi::Record)]
pub struct QuoteLineRecord {
    /// board, edge_tape, hardware or labour.
    pub section: String,
    /// The price list key: board or hardware id, `edge_tape` or `labour`.
    pub key: String,
    pub description: String,
    pub quantity: f64,
    pub unit: String,
    pub unit_price: Option<f64>,
    pub total: f64,
}

#[derive(uniffi::Record)]
pub struct QuoteRecord {
    pub currency: String,
    pub lines: Vec<QuoteLineRecord>,
    pub cost: f64,
    pub markup: f64,
    pub tax: f64,
    pub total: f64,
    pub missing: Vec<String>,
    pub unplaced: Vec<String>,
}

fn job_quote_core(
    items: &JobItems,
    catalog_dir: &str,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: &str,
    prices_json: &str,
) -> Result<cabinet_core::quote::Quote, CoreError> {
    let mut prices: cabinet_core::quote::PriceList = if prices_json.trim().is_empty() {
        Default::default()
    } else {
        serde_json::from_str(prices_json).map_err(invalid)?
    };
    // The shop's own prices win; the supplier's list prices fill what the shop left unpriced.
    prices.fill_from_hardware_catalog();
    let (nesting, _) = job_nesting(
        items,
        catalog_dir,
        kerf,
        trim,
        router,
        &offcuts(offcuts_json)?,
    )?;
    let built = job_lists(items)?;
    let cut = job_cut_list(&built, &items.placed);
    let cabinets = built.iter().filter(|(_, c)| c.is_some()).count();
    let lists: Vec<_> = built.into_iter().map(|(list, _)| list).collect();
    let bom = cabinet_core::bom::hardware_bom(&lists);
    let mut q = cabinet_core::quote::quote(&nesting, &cut, &bom, cabinets, &prices);
    // The price list keys lines by board id; people read the board's name.
    for l in &mut q.lines {
        if l.key != board_label(&l.key) {
            l.description = l.description.replacen(&l.key, &board_label(&l.key), 1);
        }
    }
    Ok(q)
}

/// What the job costs from the shop's price list (JSON, as `cabinet_core::quote::PriceList`).
#[uniffi::export]
pub fn job_quote(
    items: JobItems,
    catalog_dir: String,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: String,
    prices_json: String,
) -> Result<QuoteRecord, CoreError> {
    let q = job_quote_core(
        &items,
        &catalog_dir,
        kerf,
        trim,
        router,
        &offcuts_json,
        &prices_json,
    )?;
    Ok(QuoteRecord {
        currency: q.currency,
        lines: q
            .lines
            .into_iter()
            .map(|l| QuoteLineRecord {
                section: serde_json::to_value(l.section)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default(),
                key: l.key,
                description: l.description,
                quantity: l.quantity,
                unit: l.unit,
                unit_price: l.unit_price,
                total: l.total,
            })
            .collect(),
        cost: q.cost,
        markup: q.markup,
        tax: q.tax,
        total: q.total,
        missing: q.missing,
        unplaced: q.unplaced,
    })
}

/// The quote as a PDF table.
#[uniffi::export]
// Swift calls it with named arguments; a settings record would only wrap the same values.
#[allow(clippy::too_many_arguments)]
pub fn quote_pdf(
    items: JobItems,
    catalog_dir: String,
    job: String,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: String,
    prices_json: String,
) -> Result<Vec<u8>, CoreError> {
    let q = job_quote_core(
        &items,
        &catalog_dir,
        kerf,
        trim,
        router,
        &offcuts_json,
        &prices_json,
    )?;
    let money = |v: f64| format!("{v:.2}#");
    let mut rows: Vec<Vec<String>> = q
        .lines
        .iter()
        .map(|l| {
            vec![
                l.description.clone(),
                format!("{}#", l.quantity),
                l.unit.clone(),
                l.unit_price.map_or("no price#".into(), money),
                money(l.total),
            ]
        })
        .collect();
    rows.push(vec![String::new(); 5]);
    for (label, v) in [
        ("Cost", q.cost),
        ("Markup", q.markup),
        ("Tax", q.tax),
        (
            if q.unplaced.is_empty() {
                "Total"
            } else {
                "Partial total"
            },
            q.total,
        ),
    ] {
        rows.push(vec![
            format!("{label} ({})", q.currency),
            "#".into(),
            String::new(),
            "#".into(),
            money(v),
        ]);
    }
    if !q.missing.is_empty() {
        rows.push(vec![String::new(); 5]);
        rows.push(vec![
            format!(
                "No price yet for {} lines: the total is short by them",
                q.missing.len()
            ),
            "#".into(),
            String::new(),
            "#".into(),
            "#".into(),
        ]);
    }
    rows.extend(
        q.unplaced
            .iter()
            .map(|part| vec![format!("No stock for {part}")]),
    );
    Ok(cabinet_sheets::pdf::table_pdf(
        if q.unplaced.is_empty() {
            "Quote"
        } else {
            "Draft quote - material excluded"
        },
        &job,
        &["Description", "Qty#", "Unit", "Price#", "Total#"],
        &[150.0, 25.0, 20.0, 35.0, 37.0],
        &rows,
    ))
}

/// The quote as the customer sees it: one price per cabinet, filler and end panel, tax included.
#[uniffi::export]
// Swift calls it with named arguments; a settings record would only wrap the same values.
#[allow(clippy::too_many_arguments)]
pub fn customer_quote_pdf(
    items: JobItems,
    catalog_dir: String,
    job: String,
    kerf: f64,
    trim: f64,
    router: bool,
    offcuts_json: String,
    prices_json: String,
) -> Result<Vec<u8>, CoreError> {
    let mut prices: cabinet_core::quote::PriceList = if prices_json.trim().is_empty() {
        Default::default()
    } else {
        serde_json::from_str(prices_json.as_str()).map_err(invalid)?
    };
    prices.fill_from_hardware_catalog();
    let q = job_quote_core(
        &items,
        &catalog_dir,
        kerf,
        trim,
        router,
        &offcuts_json,
        &prices_json,
    )?;
    let (nesting, _) = job_nesting(
        &items,
        &catalog_dir,
        kerf,
        trim,
        router,
        &offcuts(&offcuts_json)?,
    )?;
    let built = job_lists(&items)?;
    let ids: Vec<String> = built
        .iter()
        .filter_map(|(_, c)| c.as_ref().map(|c| c.id.clone()))
        .collect();
    let lists: Vec<PartList> = built.iter().map(|(l, _)| l.clone()).collect();
    let cut = job_cut_list(&built, &items.placed);
    let shares = cabinet_core::quote::per_cabinet(&nesting, &cut, &lists, &ids, &prices);
    let describe = |id: &str| {
        built
            .iter()
            .find_map(|(_, c)| c.as_ref().filter(|c| c.id == id))
            .map(|c| {
                let kind = serde_json::to_value(c.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
                    .unwrap_or_default();
                format!(
                    "{id}  {kind}, {:.0} × {:.0} × {:.0} mm",
                    c.width, c.height, c.depth
                )
            })
            .unwrap_or_else(|| id.to_string())
    };
    let mut rows: Vec<Vec<String>> = shares
        .iter()
        .map(|c| vec![describe(&c.cabinet), format!("{:.2}#", c.total)])
        .collect();
    rows.push(vec![String::new(), String::new()]);
    rows.push(vec![
        format!(
            "{} ({}, including {:.2} tax)",
            if q.unplaced.is_empty() {
                "Total"
            } else {
                "Partial total"
            },
            q.currency,
            q.tax
        ),
        format!("{:.2}#", q.total),
    ]);
    if !q.missing.is_empty() {
        rows.push(vec![
            "Draft: some prices are still missing".into(),
            "#".into(),
        ]);
    }
    rows.extend(
        q.unplaced
            .iter()
            .map(|part| vec![format!("No stock for {part}")]),
    );
    Ok(cabinet_sheets::pdf::table_pdf(
        if q.unplaced.is_empty() {
            "Quote"
        } else {
            "Draft quote - material excluded"
        },
        &job,
        &["Item", "Price#"],
        &[220.0, 47.0],
        &rows,
    ))
}

/// The benchtop schedule for the benchtop maker: a summary, then each piece's sheet.
#[uniffi::export]
pub fn benchtops_pdf(items: JobItems, job: String) -> Result<Vec<u8>, CoreError> {
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    Ok(cabinet_sheets::benchtops::benchtops_pdf(
        &named_lists(&lists),
        &job,
    ))
}

/// An exploded assembly drawing per cabinet with its parts list, as a PDF.
#[uniffi::export]
pub fn assembly_pdf(items: JobItems, job: String) -> Result<Vec<u8>, CoreError> {
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    Ok(cabinet_sheets::assembly::assembly_pdf(
        &named_lists(&lists),
        &job,
    ))
}

/// The run's lists (not cabinets kept where they were drawn) and its return walls.
fn run_for_drawing(items: &JobItems) -> Result<(Vec<PartList>, Option<Walls>), CoreError> {
    let walls = items.items_json.iter().find_map(|j| match parse_item(j) {
        Ok(RunItem::Walls(w)) => Some(w),
        _ => None,
    });
    let lists = job_lists(items)?
        .into_iter()
        .map(|(l, _)| l)
        .filter(|l| !items.placed.contains(&l.cabinet))
        .collect();
    Ok((lists, walls))
}

/// The run's front elevation as SVG; empty with nothing in the run.
#[uniffi::export]
pub fn elevation_svg(items: JobItems, job: String) -> Result<String, CoreError> {
    let (lists, walls) = run_for_drawing(&items)?;
    Ok(cabinet_sheets::elevation::elevation_svg(&lists, walls.as_ref(), &job).unwrap_or_default())
}

/// The run's front elevation as a PDF.
#[uniffi::export]
pub fn elevation_pdf(items: JobItems, job: String) -> Result<Vec<u8>, CoreError> {
    let (lists, walls) = run_for_drawing(&items)?;
    cabinet_sheets::elevation::elevation_pdf(&lists, walls.as_ref(), &job)
        .ok_or_else(|| invalid("nothing in the run to draw"))
}

/// The run's front elevation as a DXF file.
#[uniffi::export]
pub fn elevation_dxf(items: JobItems) -> Result<String, CoreError> {
    let (lists, walls) = run_for_drawing(&items)?;
    cabinet_sheets::elevation::elevation_dxf(&lists, walls.as_ref())
        .ok_or_else(|| invalid("nothing in the run to draw"))
}

/// The whole job as one STEP file, made with `cli` (`solidcraft-cli`). Blocking: call it off the
/// main thread.
#[uniffi::export]
pub fn job_step(items: JobItems, detail: String, cli: String) -> Result<Vec<u8>, CoreError> {
    let detail = match detail.as_str() {
        "design" => Detail::Design,
        "manufacturing" => Detail::Manufacturing,
        "exact" => Detail::Exact,
        other => return Err(invalid(format!("unknown detail level {other}"))),
    };
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    solidcraft_bridge::step::job_step(&lists, detail, Path::new(&cli)).map_err(|e| {
        CoreError::SolidCraft {
            message: e.to_string(),
        }
    })
}

/// One part's DXF file for CNC (see `cabinet_sheets::dxf` for the layers).
#[derive(uniffi::Record)]
pub struct DxfRecord {
    /// The part name, `-back` for its second face; no extension.
    pub name: String,
    pub contents: String,
}

/// Every part's DXF files.
#[uniffi::export]
pub fn job_dxfs(items: JobItems) -> Result<Vec<DxfRecord>, CoreError> {
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    Ok(cabinet_sheets::dxf::job_dxfs(&lists)
        .into_iter()
        .map(|f| DxfRecord {
            name: f.name,
            contents: f.contents,
        })
        .collect())
}

/// One line of the hardware bill.
#[derive(uniffi::Record)]
pub struct BomRecord {
    pub item: String,
    pub brand: String,
    /// The supplier's article number from the hardware catalog, or "not catalogued".
    pub article: String,
    pub description: String,
    pub quantity: u32,
    pub cabinets: String,
}

fn bom_records(items: &JobItems, catalog_dir: &str) -> Result<Vec<BomRecord>, CoreError> {
    use cabinet_core::bom::{NOT_CATALOGUED, hardware_bom};
    let lists: Vec<PartList> = job_lists(items)?.into_iter().map(|(l, _)| l).collect();
    let cat = cabinet_catalog::Catalog::load(std::path::Path::new(catalog_dir)).map_err(invalid)?;
    Ok(hardware_bom(&lists)
        .into_iter()
        .map(|r| {
            let found = cat.hardware_item(&r.item);
            BomRecord {
                brand: found.map(|h| h.brand.clone()).unwrap_or_default(),
                article: found
                    .map(|h| h.article.clone())
                    .unwrap_or_else(|| NOT_CATALOGUED.into()),
                item: r.item,
                description: r.description,
                quantity: r.quantity,
                cabinets: r.cabinets.join(" "),
            }
        })
        .collect())
}

/// The job's hardware, one row per item, with article numbers from the catalog at `catalog_dir`.
#[uniffi::export]
pub fn hardware_bom(items: JobItems, catalog_dir: String) -> Result<Vec<BomRecord>, CoreError> {
    bom_records(&items, &catalog_dir)
}

#[uniffi::export]
pub fn hardware_bom_csv(items: JobItems, catalog_dir: String) -> Result<String, CoreError> {
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    let cat =
        cabinet_catalog::Catalog::load(std::path::Path::new(&catalog_dir)).map_err(invalid)?;
    Ok(cabinet_core::bom::bom_csv(
        &cabinet_core::bom::hardware_bom(&lists),
        |id| {
            cat.hardware_item(id)
                .map(|h| (h.brand.clone(), h.article.clone()))
        },
    ))
}

#[uniffi::export]
pub fn hardware_bom_pdf(
    items: JobItems,
    catalog_dir: String,
    job: String,
) -> Result<Vec<u8>, CoreError> {
    let rows: Vec<Vec<String>> = bom_records(&items, &catalog_dir)?
        .into_iter()
        .map(|r| {
            vec![
                format!("{}#", r.quantity),
                r.description,
                r.brand,
                r.article,
                r.item,
                r.cabinets,
            ]
        })
        .collect();
    Ok(cabinet_sheets::pdf::table_pdf(
        "Hardware",
        &job,
        &[
            "Qty#",
            "Description",
            "Brand",
            "Article",
            "Item",
            "Cabinets",
        ],
        &[14.0, 92.0, 22.0, 30.0, 70.0, 39.0],
        &rows,
    ))
}

/// The render setup the app saves in the design: SolidCraft 0.20's built-in renderer offers the
/// `preview` mode only.
const RENDER_SETUP: &str = "Cabinet Studio";

/// A three-quarter view from the front that takes in every part of `lists`: SolidCraft's own
/// isometric angles, aimed at the middle, far enough back for the whole box.
fn render_camera(lists: &[PartList]) -> serde_json::Value {
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for p in lists.iter().flat_map(|l| &l.parts) {
        let (a, b) = (p.bounds.min.to_array(), p.bounds.max().to_array());
        for i in 0..3 {
            lo[i] = lo[i].min(a[i]);
            hi[i] = hi[i].max(b[i]);
        }
    }
    if lo[0] > hi[0] {
        (lo, hi) = ([0.0; 3], [600.0; 3]);
    }
    let centre: Vec<f64> = (0..3).map(|i| (lo[i] + hi[i]) / 2.0).collect();
    let diagonal = (0..3).map(|i| (hi[i] - lo[i]).powi(2)).sum::<f64>().sqrt();
    serde_json::json!({
        "target": centre,
        "yaw": -std::f64::consts::FRAC_PI_4,
        "pitch": 0.45,
        "distance": 1.35 * diagonal,
        "fov": 0.0,
        "roll": 0.0,
        "up": "z",
    })
}

/// Renders the design open in SolidCraft to a PNG at `path`, `width` × `height` pixels, framed on
/// the job's cabinets, and returns the path. Saves (or updates) a render setup named "Cabinet
/// Studio" in the design. Blocking, up to two minutes: call it off the main thread.
#[uniffi::export]
pub fn render_png(
    items: JobItems,
    port: u16,
    path: String,
    width: u32,
    height: u32,
) -> Result<String, CoreError> {
    let sc = |e: solidcraft_bridge::Error| CoreError::SolidCraft {
        message: e.to_string(),
    };
    let lists: Vec<PartList> = job_lists(&items)?.into_iter().map(|(l, _)| l).collect();
    let mut client = Client::connect(port).map_err(sc)?;
    client
        .execute(
            "render.settings.set",
            serde_json::json!({ "name": RENDER_SETUP, "set": {
                "mode": "preview", "width": width, "height": height, "camera": render_camera(&lists)
            } }),
        )
        .map_err(sc)?;
    let started = client
        .execute("render.start", serde_json::json!({ "setup": RENDER_SETUP }))
        .map_err(sc)?;
    let job = started["job"].clone();
    if job.is_null() {
        return Err(invalid(format!(
            "SolidCraft started no render job: {started}"
        )));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        // The status names its error when the job failed; otherwise the export succeeds once the
        // image is done.
        let status = client
            .execute("render.status", serde_json::json!({ "job": job }))
            .map_err(sc)?;
        if let Some(e) = status.get("error").filter(|e| !e.is_null()) {
            return Err(CoreError::SolidCraft {
                message: format!("the render failed: {e}"),
            });
        }
        let exported = client.execute(
            "render.export",
            serde_json::json!({ "job": job, "path": path, "overwrite": true }),
        );
        if exported.is_ok() {
            return Ok(path);
        }
        if std::time::Instant::now() > deadline {
            return Err(CoreError::SolidCraft {
                message: format!("the render did not finish in two minutes: {status}"),
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// Whether a SolidCraft app answers on `port`.
#[uniffi::export]
pub fn solidcraft_reachable(port: u16) -> bool {
    Client::connect(port)
        .and_then(|mut c| c.request("ui.inspect", serde_json::json!({})))
        .is_ok()
}

/// What [`prepare_supplier_cad`] found and did.
#[derive(uniffi::Record)]
pub struct SupplierCadReport {
    pub models: u32,
    pub converted: u32,
    /// Articles with a model, sorted.
    pub articles: Vec<String>,
}

/// Turns the STEP files under `vendor_dir` into meshes the app can draw, with SolidCraft's
/// command-line tool at `cli`. Converts only new or changed files. Blocking.
#[uniffi::export]
pub fn prepare_supplier_cad(
    vendor_dir: String,
    cli: String,
) -> Result<SupplierCadReport, CoreError> {
    let (models, converted) = vendor::prepare(Path::new(&vendor_dir), Path::new(&cli))
        .map_err(|e| invalid(e.to_string()))?;
    let mut articles: Vec<String> = models.iter().map(|m| m.article.clone()).collect();
    articles.sort();
    articles.dedup();
    Ok(SupplierCadReport {
        models: models.len() as u32,
        converted: converted as u32,
        articles,
    })
}

/// A supplier model to draw: its mesh file and where it goes, model mm → design mm, row-major
/// 3 × 4.
#[derive(uniffi::Record)]
pub struct HardwareModel {
    pub name: String,
    pub article: String,
    pub mesh: String,
    pub transform: Vec<f64>,
}

/// The supplier models for every item of the job that has one prepared under `vendor_dir`.
#[uniffi::export]
pub fn hardware_models(job: JobItems, vendor_dir: String) -> Result<Vec<HardwareModel>, CoreError> {
    let Some(index) = vendor::load_index(Path::new(&vendor_dir)) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (list, _) in job_lists(&job)? {
        // Handles are drawn by the panel summary, where they swing with their fronts.
        for m in vendor::resolve(&cad_placements(&list), &index)
            .into_iter()
            .filter(|m| !m.name.contains(".Handle"))
        {
            out.push(HardwareModel {
                name: m.name,
                article: m.article,
                mesh: m.stl.display().to_string(),
                transform: m.transform.to_vec(),
            });
        }
    }
    Ok(out)
}

/// A triangle mesh in model mm: three positions and three normals per triangle.
#[derive(uniffi::Record)]
pub struct MeshData {
    pub positions: Vec<f32>,
    pub normals: Vec<f32>,
}

#[uniffi::export]
pub fn load_mesh(path: String) -> Result<MeshData, CoreError> {
    let m = vendor::load_stl(Path::new(&path)).map_err(|e| invalid(e.to_string()))?;
    Ok(MeshData {
        positions: m.positions,
        normals: m.normals,
    })
}

/// One solid of a stand-in, for the viewport: a box, or a cylinder from `base` along `axis`
/// (0 = x, 1 = y, 2 = z) towards + when `positive`.
#[derive(uniffi::Record)]
pub struct StandInShape {
    pub name: String,
    pub item: String,
    pub cylinder: bool,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub width: f64,
    pub depth: f64,
    pub height: f64,
    pub axis: u8,
    pub positive: bool,
    pub diameter: f64,
    pub length: f64,
}

/// The stand-in shapes of the job's hardware (legs, and hinges and runners), except those whose
/// supplier model `hardware_models` returns for `vendor_dir`.
#[uniffi::export]
pub fn stand_in_shapes(job: JobItems, vendor_dir: String) -> Result<Vec<StandInShape>, CoreError> {
    use cabinet_core::geom::Axis;
    use cabinet_core::standins::{Shape, stand_ins};
    let index = vendor::load_index(Path::new(&vendor_dir)).unwrap_or_default();
    let mut out = Vec::new();
    for (list, _) in job_lists(&job)? {
        let real: std::collections::HashSet<String> =
            vendor::resolve(&cad_placements(&list), &index)
                .into_iter()
                .map(|m| m.name)
                .collect();
        for s in stand_ins(&list) {
            // Each part stands in on its own: a real runner keeps its box side's stand-in.
            if real.contains(&s.name) {
                continue;
            }
            for shape in &s.shapes {
                let mut r = StandInShape {
                    name: s.name.clone(),
                    item: s.item.clone(),
                    cylinder: false,
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    width: 0.0,
                    depth: 0.0,
                    height: 0.0,
                    axis: 2,
                    positive: true,
                    diameter: 0.0,
                    length: 0.0,
                };
                match shape {
                    Shape::Box(b) => {
                        (r.x, r.y, r.z) = (b.min.x, b.min.y, b.min.z);
                        (r.width, r.depth, r.height) = (b.size.x, b.size.y, b.size.z);
                    }
                    Shape::Cylinder {
                        base,
                        axis,
                        diameter,
                        height,
                    } => {
                        r.cylinder = true;
                        (r.x, r.y, r.z) = (base.x, base.y, base.z);
                        r.axis = match axis.axis {
                            Axis::X => 0,
                            Axis::Y => 1,
                            Axis::Z => 2,
                        };
                        r.positive = axis.positive;
                        (r.diameter, r.length) = (*diameter, *height);
                    }
                }
                out.push(r);
            }
        }
    }
    Ok(out)
}

/// Builds the cabinets in the running SolidCraft. Blocking: call it off the main thread.
/// Cabinets already in the design (same component name) are replaced in place. Beyond Design
/// detail, hardware with a prepared supplier model under `vendor_dir` goes in as that model.
#[uniffi::export]
pub fn send_to_solidcraft(
    job: JobItems,
    detail: String,
    port: u16,
    vendor_dir: String,
    board_colours: std::collections::HashMap<String, String>,
    catalog_dir: String,
) -> Result<String, CoreError> {
    let sections = lining_sections(Path::new(&catalog_dir));
    let slab_looks = slab_looks(Path::new(&catalog_dir));
    let colours: std::collections::BTreeMap<String, String> = board_colours.into_iter().collect();
    let sc = |e: solidcraft_bridge::Error| CoreError::SolidCraft {
        message: e.to_string(),
    };
    let detail = match detail.as_str() {
        "design" => Detail::Design,
        "manufacturing" => Detail::Manufacturing,
        "exact" => Detail::Exact,
        other => return Err(invalid(format!("unknown detail level {other}"))),
    };
    let mut client = Client::connect(port).map_err(sc)?;
    let vendor_path = Path::new(&vendor_dir);
    let index = vendor::load_index(vendor_path);
    let mut report = Vec::new();
    let lists = job_lists(&job)?;
    let centre = run_centre(&lists);
    let fallback_paints = job_paints(&lists);
    for (list, cab) in lists {
        let cab_standard_paints = cab.as_ref().map(|c| c.standard.paints.clone());
        // One batch replaces an earlier build of this item and keeps it where the user moved it
        // in SolidCraft. Only cabinets carry a spec to load back (SC-3).
        let existing = find_existing(&client.components().map_err(sc)?, &list.cabinet);
        let spec = cab
            .map(|c| serde_json::to_value(&c).map_err(invalid))
            .transpose()?;
        let placements = cad_placements(&list);
        let models = index
            .as_ref()
            .map(|index| models_for(detail, &placements, index))
            .unwrap_or_default();
        // A handle with no model simply would not appear: say so rather than leave a mystery.
        let unmodelled = placements
            .iter()
            .filter(|p| p.item.starts_with("handle."))
            .filter(|p| !models.iter().any(|m| m.name == p.name))
            .count();
        if unmodelled > 0 {
            report.push(format!(
                "{}: {unmodelled} handles have no model; check the supplier folder in Settings",
                list.cabinet
            ));
        }
        let real: Vec<String> = models.iter().map(|m| m.name.clone()).collect();
        let cmds = replace_cabinet(&list, detail, spec.as_ref(), existing.as_ref(), &real);
        let r = client.batch(&cmds).map_err(sc)?;
        // Linings' routed faces: the build isn't right without them, so a refusal is reported.
        let routing = solidcraft_bridge::lining_cuts(&list, &sections, centre);
        if !routing.is_empty() {
            let mut cmds = vec![serde_json::json!({
                "command": "component.activate", "params": { "component": list.cabinet }
            })];
            cmds.extend(routing);
            cmds.push(serde_json::json!({
                "command": "component.activate", "params": { "component": "root" }
            }));
            client.batch(&cmds).map_err(sc)?;
        }
        // The boards' own colours. One the engine refuses should not lose the build.
        let painted = solidcraft_bridge::board_colours(&list, &colours);
        if !painted.is_empty() {
            let _ = client.batch(&painted);
        }
        let stone = solidcraft_bridge::board_paints(&list, &slab_looks);
        if !stone.is_empty() {
            let _ = client.batch(&stone);
        }
        let painted = cab_paints(&fallback_paints, cab_standard_paints.as_ref())
            .into_iter()
            .map(|(board, p)| {
                let roughness = finish_roughness(Path::new(&catalog_dir), &p.finish);
                (board, (p.colour, roughness))
            })
            .collect();
        let paint = solidcraft_bridge::board_paints(&list, &painted);
        if !paint.is_empty() {
            let _ = client.batch(&paint);
        }
        // Supplier models load files, which a batch refuses: one request each.
        for c in hardware_inserts(&list.cabinet, &models) {
            let command = c["command"].as_str().unwrap_or_default();
            let done = client.execute_reading(command, c["params"].clone(), &[vendor_path]);
            // A colour the engine refuses should not lose the model already placed.
            if command != "appearance.assign" {
                done.map_err(sc)?;
            }
        }
        report.push(format!(
            "{}: {} commands in {:.1} s{}",
            list.cabinet,
            cmds.len(),
            r["total_ms"].as_f64().unwrap_or(0.0) / 1000.0,
            if models.is_empty() {
                String::new()
            } else {
                format!(", {} supplier models", models.len())
            }
        ));
    }
    Ok(report.join("\n"))
}

/// A cabinet made from a box drawn in SolidCraft.
#[derive(uniffi::Record)]
pub struct DrawnCabinet {
    pub id: String,
    pub json: String,
    /// The box body it was made from.
    pub source: String,
}

#[derive(uniffi::Record)]
pub struct BoxImport {
    pub cabinets: Vec<DrawnCabinet>,
    /// Selected bodies that were not made into cabinets, with the reason.
    pub skipped: Vec<String>,
}

/// Turns each box selected in SolidCraft into a cabinet of its size and position. Ids follow the
/// kind's letter and skip `taken_ids`. Blocking: call it off the main thread.
#[uniffi::export]
pub fn cabinets_from_selection(port: u16, taken_ids: Vec<String>) -> Result<BoxImport, CoreError> {
    let sc = |e: solidcraft_bridge::Error| CoreError::SolidCraft {
        message: e.to_string(),
    };
    let mut client = Client::connect(port).map_err(sc)?;
    let bodies = selected_bodies(&client.inspect().map_err(sc)?);
    let mut taken = taken_ids;
    let mut out = BoxImport {
        cabinets: Vec::new(),
        skipped: Vec::new(),
    };
    for body in bodies {
        let bounds = match cuboid(&client.faces(&body).map_err(sc)?) {
            Ok(b) => b,
            Err(why) => {
                out.skipped.push(format!("{body} {why}"));
                continue;
            }
        };
        let kind = CabinetKind::for_box(&bounds);
        let id = next_id(kind, &taken);
        let cab = Cabinet::from_box(id.clone(), bounds);
        if let Err(e) = build_cabinet(&cab) {
            out.skipped.push(format!("{body}: {e}"));
            continue;
        }
        taken.push(id.clone());
        out.cabinets.push(DrawnCabinet {
            id,
            json: serde_json::to_string(&cab.clone().sectioned()).map_err(invalid)?,
            source: body,
        });
    }
    Ok(out)
}

/// `B01`, `B02`... for base cabinets, the first one not taken. Same scheme as the app's Add menu.
fn next_id(kind: CabinetKind, taken: &[String]) -> String {
    let letter = serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().and_then(|s| s.chars().next()))
        .unwrap_or('C')
        .to_ascii_uppercase();
    (1..)
        .map(|n| format!("{letter}{n:02}"))
        .find(|id| !taken.contains(id))
        .unwrap()
}

/// The cabinets built into the design open in SolidCraft, as cabinet JSON. Components whose stored
/// spec this version cannot read are left out. Blocking.
#[uniffi::export]
pub fn cabinets_in_design(port: u16) -> Result<Vec<String>, CoreError> {
    let sc = |e: solidcraft_bridge::Error| CoreError::SolidCraft {
        message: e.to_string(),
    };
    let mut client = Client::connect(port).map_err(sc)?;
    Ok(solidcraft_bridge::design::cabinets_in_design(&mut client)
        .map_err(sc)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<Cabinet>(v).ok())
        .filter_map(|c| serde_json::to_string(&c.sectioned()).ok())
        .collect())
}

/// Hides bodies in SolidCraft (the boxes cabinets were made from). Blocking.
#[uniffi::export]
pub fn hide_bodies(port: u16, bodies: Vec<String>) -> Result<(), CoreError> {
    let sc = |e: solidcraft_bridge::Error| CoreError::SolidCraft {
        message: e.to_string(),
    };
    let mut client = Client::connect(port).map_err(sc)?;
    client
        .execute(
            "browser.visibility",
            serde_json::json!({ "visible": false, "items": bodies }),
        )
        .map_err(sc)?;
    Ok(())
}

#[uniffi::export]
pub fn load_boards(catalog_dir: String) -> Result<Vec<BoardRecord>, CoreError> {
    let cat =
        cabinet_catalog::Catalog::load(std::path::Path::new(&catalog_dir)).map_err(invalid)?;
    if let Ok(mut names) = BOARD_NAMES.write() {
        *names = Some(
            cat.boards
                .iter()
                .map(|b| {
                    let mut name = vec![b.brand.as_str(), b.decor.as_str()];
                    if !b.finish.is_empty() && !b.decor.contains(&b.finish) {
                        name.push(&b.finish);
                    }
                    (b.id.clone(), name.join(" "))
                })
                .collect(),
        );
    }
    let profiles: Vec<_> = cat
        .boards
        .iter()
        .map(|b| cat.profile_of(b).cloned())
        .collect();
    // Each brand's decor pictures, as `scripts/fetch_board_images.py` records them.
    let mut images: std::collections::HashMap<String, serde_json::Value> = Default::default();
    let image_of = |images: &mut std::collections::HashMap<String, serde_json::Value>,
                    b: &cabinet_catalog::Board| {
        let brand = b.brand.to_lowercase().replace(' ', "-");
        let file = images.entry(brand.clone()).or_insert_with(|| {
            std::fs::read_to_string(
                Path::new(&catalog_dir)
                    .join("textures")
                    .join(format!("{brand}.json")),
            )
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(serde_json::Value::Null)
        });
        file["images"][&b.decor]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let pictures: Vec<String> = cat
        .boards
        .iter()
        .map(|b| image_of(&mut images, b))
        .collect();
    Ok(cat
        .boards
        .into_iter()
        .zip(profiles)
        .zip(pictures)
        .map(|((b, profile), image)| BoardRecord {
            image,
            profile_shape: profile
                .as_ref()
                .and_then(|p| serde_json::to_value(p.shape).ok())
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default(),
            profile_module: profile.as_ref().map_or(0.0, |p| p.module),
            profile_groove: profile
                .as_ref()
                .and_then(|p| p.groove.or(p.radius.map(|r| r.min(p.module / 2.0))))
                .unwrap_or(0.0),
            sheets: b
                .sheets
                .iter()
                .map(|s| format!("{:.0} × {:.0}", s.length, s.width))
                .collect(),
            substrate: serde_json::to_value(b.substrate)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default(),
            verified: b.source.verified,
            kind: serde_json::to_value(b.kind)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default(),
            id: b.id,
            brand: b.brand,
            range: b.range,
            decor: b.decor,
            finish: b.finish,
            thickness: b.thickness,
            preview_colour: b.preview_colour,
            grained: b.grained,
        })
        .collect())
}

#[derive(uniffi::Record)]
pub struct ShadowTapeRecord {
    pub id: String,
    pub label: String,
    pub colour: String,
    pub thickness: f64,
    pub width: f64,
}

#[uniffi::export]
pub fn shadow_tapes(catalog_dir: String) -> Result<Vec<ShadowTapeRecord>, CoreError> {
    let cat = cabinet_catalog::Catalog::load(Path::new(&catalog_dir)).map_err(invalid)?;
    Ok(cat
        .edge_tapes
        .iter()
        .map(|t| {
            let colour = cat
                .boards
                .iter()
                .find(|b| b.brand == t.brand && b.decor == t.decor && b.finish == t.finish)
                .map(|b| b.preview_colour.clone())
                .filter(|c| !c.is_empty())
                .unwrap_or_default();
            ShadowTapeRecord {
                id: t.id.clone(),
                label: format!(
                    "{} — {} {} · {} mm{}",
                    t.brand,
                    t.decor,
                    t.finish,
                    t.thickness,
                    t.width
                        .map_or_else(String::new, |w| format!(" × {w} mm wide"))
                ),
                colour,
                thickness: t.thickness,
                width: t.width.unwrap_or(0.0),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> String {
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../catalog").to_string()
    }

    /// BENCH-17: the view drew pencil round, bullnose and bevel edges square.
    #[test]
    fn edge_finishes_reach_the_view_as_corner_cuts() {
        use cabinet_core::geom::{Aabb, Vec3};
        let top = Aabb::new(Vec3::new(0.0, -20.0, 870.0), Vec3::new(1000.0, 620.0, 20.0));
        // The upper front arris: along x, at the front face and the top.
        let front = Vec3::new(500.0, -20.0, 890.0);
        let bevel = edge_finish_cuts(top, front, 2.0, true);
        assert_eq!(
            bevel,
            vec![0.0, -20.0, 888.0, 1000.0, -18.0, 890.0, 500.0, -20.0, 890.0]
        );
        let round = edge_finish_cuts(top, front, 10.0, false);
        assert_eq!(round.len(), 5 * 9);
        for cut in round.chunks(9) {
            // Each takes off the arris, from inside the slab, no deeper than the radius.
            assert_eq!(&cut[6..], &[500.0, -20.0, 890.0]);
            assert!(
                cut[1] == -20.0 && cut[4] > -20.0 && cut[4] <= -10.0,
                "{cut:?}"
            );
            assert!(
                cut[5] == 890.0 && cut[2] < 890.0 && cut[2] >= 880.0,
                "{cut:?}"
            );
        }
        // The 45-degree tangent cuts both legs at r(2 - root 2).
        let mid = &round[18..27];
        assert!((mid[4] + 20.0 - 10.0 * (2.0 - 2f64.sqrt())).abs() < 1e-9);
        // A rounded plan corner runs up the thickness; a big radius gets more facets.
        let corner = edge_finish_cuts(top, Vec3::new(0.0, -20.0, 880.0), 100.0, false);
        assert_eq!(corner.len(), 15 * 9);
        assert!(
            corner
                .chunks(9)
                .all(|c| c[2] == 870.0 && c[5] == 890.0 && c[0] == 0.0 && c[1] == -20.0)
        );
        // A lower arris at the left end runs along y and cuts upwards and inwards.
        let end = edge_finish_cuts(top, Vec3::new(0.0, 290.0, 870.0), 2.0, true);
        assert_eq!(
            end,
            vec![0.0, -20.0, 870.0, 2.0, 600.0, 872.0, 0.0, 290.0, 870.0]
        );
    }

    #[test]
    fn outputs_name_a_catalog_board_rather_than_its_id() {
        let id = "polytec.commercial.angora-oak-woodmatt.18.mr-mdf";
        load_boards(catalog()).unwrap();
        let mut base = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        base.standard.front_board = id.into();
        let job = || JobItems {
            items_json: vec![serde_json::to_string(&base).unwrap()],
            placed: Vec::new(),
        };
        let rows = cut_list_rows(job()).unwrap();
        let door = rows.iter().find(|r| r.part == "B01.Door1").unwrap();
        assert_eq!(door.board, "Polytec Angora Oak Woodmatt");
        assert!(!cut_list_csv(job()).unwrap().contains(id));
        let svg = cut_sheet_svg(job(), "B01.Door1".into(), "Job".into()).unwrap();
        assert!(svg.contains("Polytec Angora Oak Woodmatt") && !svg.contains(id));
    }

    fn door_thickness(json: &str) -> f64 {
        let list = build_cabinet(&parse(json).unwrap()).unwrap();
        list.part("B01.Door1").unwrap().thickness()
    }

    #[test]
    fn changing_the_front_board_changes_the_door_thickness() {
        let json = new_cabinet("B01".into(), "base".into()).unwrap();
        let sixteen = assign_board(
            json.clone(),
            "front".into(),
            "polytec.decorative.classic-white-matt.16.mr-mdf".into(),
            catalog(),
        )
        .unwrap();
        assert_eq!(door_thickness(&sixteen), 16.0);
        let eighteen = assign_board(
            sixteen,
            "front".into(),
            "polytec.decorative.classic-white-matt.18.mr-mdf".into(),
            catalog(),
        )
        .unwrap();
        assert_eq!(door_thickness(&eighteen), 18.0);
        let cab = parse(&eighteen).unwrap();
        assert_eq!(
            cab.standard.front_board,
            "polytec.decorative.classic-white-matt.18.mr-mdf"
        );
    }

    #[test]
    fn an_unknown_board_is_refused() {
        let json = new_cabinet("B01".into(), "base".into()).unwrap();
        assert!(assign_board(json, "front".into(), "nope".into(), catalog()).is_err());
    }

    #[test]
    fn drawn_cabinets_take_the_next_free_id_of_their_kind() {
        let taken = vec!["B01".to_string(), "B02".to_string(), "T01".to_string()];
        assert_eq!(next_id(CabinetKind::Base, &taken), "B03");
        assert_eq!(next_id(CabinetKind::Tall, &taken), "T02");
        assert_eq!(next_id(CabinetKind::Wall, &taken), "W01");
    }

    #[test]
    fn a_job_file_round_trips_its_cabinets_standard_and_placed_ids() {
        let base = new_cabinet("B01".into(), "base".into()).unwrap();
        let wall = set_standard_option(
            new_cabinet("W01".into(), "wall".into()).unwrap(),
            "back".into(),
            "applied".into(),
        )
        .unwrap();
        let standard = serde_json::to_string(&parse(&base).unwrap().standard).unwrap();
        let file = project_json(
            "Kitchen".into(),
            standard.clone(),
            vec![base.clone(), wall.clone()],
            vec!["W01".into()],
            String::new(),
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&file).unwrap();
        assert_eq!(
            v["cabinets"][1]["overrides"],
            serde_json::json!({ "back": "applied" })
        );
        let p = open_project(file).unwrap();
        assert_eq!(p.name, "Kitchen");
        assert_eq!(p.standard_json, standard);
        assert_eq!(p.placed, vec!["W01".to_string()]);
        let cabs: Vec<Cabinet> = p.items_json.iter().map(|c| parse(c).unwrap()).collect();
        assert_eq!(cabs, vec![parse(&base).unwrap(), parse(&wall).unwrap()]);
    }

    fn job(items: &[String]) -> JobItems {
        JobItems {
            items_json: items.to_vec(),
            placed: Vec::new(),
        }
    }

    #[test]
    fn a_job_with_an_end_panel_each_side_lays_out_and_lists_every_piece() {
        let end = |id: &str| format!(r#"{{"type":"end_panel","id":"{id}","scribe":20}}"#);
        let items = vec![
            end("E01"),
            new_cabinet("B01".into(), "base".into()).unwrap(),
            r#"{"type":"filler","id":"F01","width":50}"#.to_string(),
            new_cabinet("B02".into(), "base".into()).unwrap(),
            end("E02"),
        ];
        let built = build_job(job(&items));
        assert_eq!(built.len(), 5);
        assert!(built.iter().all(|b| b.error.is_none()));
        let left_x = |i: usize| {
            built[i]
                .summary
                .as_ref()
                .unwrap()
                .panels
                .iter()
                .map(|p| p.x)
                .fold(f64::MAX, f64::min)
        };
        let ft = parse(&items[1]).unwrap().standard.front_thickness;
        assert_eq!(left_x(1), ft, "B01 after the end panel");
        assert_eq!(left_x(3), ft + 600.0 + 50.0, "B02 after the filler");
        let rows = cut_list_rows(job(&items)).unwrap();
        for part in ["E01.EndPanel", "F01.Filler", "E02.EndPanel"] {
            assert!(
                rows.iter().any(|r| r.part == part),
                "{part} in the cut list"
            );
        }
        assert!(cut_sheet_svg(job(&items), "F01.Filler".into(), "Job".into()).is_ok());
        // The job file keeps the pieces where they were.
        let standard = serde_json::to_string(&parse(&items[1]).unwrap().standard).unwrap();
        let file = project_json(
            "Kitchen".into(),
            standard,
            items.clone(),
            Vec::new(),
            String::new(),
        )
        .unwrap();
        let back = open_project(file).unwrap();
        let ids: Vec<String> = back
            .items_json
            .iter()
            .map(|j| item_id(&parse_item(j).unwrap()).to_string())
            .collect();
        assert_eq!(ids, ["E01", "B01", "F01", "B02", "E02"]);
    }

    #[test]
    fn a_cabinet_that_does_not_build_reports_its_error_and_the_rest_still_build() {
        let mut bad: serde_json::Value =
            serde_json::from_str(&new_cabinet("B02".into(), "base".into()).unwrap()).unwrap();
        bad["width"] = serde_json::json!(10.0);
        let items = vec![
            new_cabinet("B01".into(), "base".into()).unwrap(),
            bad.to_string(),
        ];
        let built = build_job(job(&items));
        assert!(built[0].summary.is_some());
        assert!(built[1].error.is_some());
    }

    #[test]
    fn the_sample_run_has_a_hardware_bill_as_csv_and_pdf() {
        let items: Vec<String> = [("B01", "base"), ("D01", "drawer_bank"), ("T01", "tall")]
            .iter()
            .map(|(id, kind)| new_cabinet(id.to_string(), kind.to_string()).unwrap())
            .collect();
        let rows = hardware_bom(job(&items), catalog()).unwrap();
        assert!(
            rows.iter()
                .any(|r| r.item.starts_with("blum.clip-top") && r.cabinets.contains("T01"))
        );
        let csv = hardware_bom_csv(job(&items), catalog()).unwrap();
        assert_eq!(csv.lines().count(), rows.len() + 1);
        let pdf = hardware_bom_pdf(job(&items), catalog(), "Sample".into()).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
    }

    fn cabinet_with_tape(id: &str, tape: f64) -> String {
        let mut cab = parse(&new_cabinet(id.into(), "base".into()).unwrap()).unwrap();
        cab.standard.edge_band_thickness = tape;
        serde_json::to_string(&cab).unwrap()
    }

    #[test]
    fn run_pieces_take_tape_from_the_nearest_cabinet_in_the_run() {
        let items = [
            cabinet_with_tape("A01", 0.5),
            cabinet_with_tape("P01", 3.0),
            r#"{"type":"end_panel","id":"E01"}"#.into(),
            r#"{"type":"end_panel","id":"E02"}"#.into(),
            cabinet_with_tape("B01", 2.0),
        ];
        let mut job = job(&items);
        job.placed.push("P01".into());
        let rows = cut_list_rows(job).unwrap();
        for (id, tape) in [("E01", 0.5), ("E02", 2.0)] {
            let row = rows.iter().find(|row| row.cabinet == id).unwrap();
            assert_eq!(
                (row.length - row.cut_length, row.width - row.cut_width),
                (tape, tape)
            );
        }
    }

    #[test]
    fn mixed_tape_door_dimensions_survive_reordering_in_csv_and_nesting() {
        let a = cabinet_with_tape("A01", 0.5);
        let b = cabinet_with_tape("B01", 2.0);
        for items in [[a.clone(), b.clone()], [b, a]] {
            let csv = cut_list_csv(job(&items)).unwrap();
            let (nested, _) = job_nesting(&job(&items), &catalog(), 4.4, 10.0, false, &[]).unwrap();
            for (name, size) in [("A01.Door1", (717., 597.)), ("B01.Door1", (714., 594.))] {
                let row = csv
                    .lines()
                    .find(|line| line.split(',').nth(1) == Some(name))
                    .unwrap();
                let fields: Vec<_> = row.split(',').collect();
                assert_eq!(
                    (
                        fields[7].parse::<f64>().unwrap(),
                        fields[8].parse::<f64>().unwrap()
                    ),
                    size
                );
                let p = nested
                    .sheets
                    .iter()
                    .flat_map(|s| &s.placements)
                    .find(|p| p.part == name)
                    .unwrap();
                let actual = if p.turned {
                    (p.rect.width, p.rect.length)
                } else {
                    (p.rect.length, p.rect.width)
                };
                assert_eq!(actual, size);
            }
        }
    }

    #[test]
    fn an_unplaced_shelf_marks_a_fully_priced_job_as_draft_in_both_pdfs() {
        for (width, fits) in [(2200, true), (3000, false)] {
            let items = [
                new_cabinet("B01".into(), "base".into()).unwrap(),
                serde_json::json!({"type":"floating_shelf", "id":"S01", "width":width}).to_string(),
            ];
            let mut prices = serde_json::json!({"boards":{"Generic":50}, "hardware":{}, "labour_per_hour":60, "edge_tape_per_m":1});
            for row in hardware_bom(job(&items), catalog()).unwrap() {
                prices["hardware"][row.item] = 5.into();
            }
            let q = job_quote(
                job(&items),
                catalog(),
                4.4,
                10.,
                false,
                String::new(),
                prices.to_string(),
            )
            .unwrap();
            assert!(q.missing.is_empty());
            assert_eq!(q.unplaced.is_empty(), fits);
            for make_pdf in [quote_pdf, customer_quote_pdf] {
                let pdf = make_pdf(
                    job(&items),
                    catalog(),
                    "Review".into(),
                    4.4,
                    10.,
                    false,
                    String::new(),
                    prices.to_string(),
                )
                .unwrap();
                let text = String::from_utf8_lossy(&pdf);
                assert_eq!(text.contains("Draft quote - material excluded"), !fits);
                assert_eq!(text.contains("Partial total"), !fits);
                assert_eq!(text.contains("No stock for S01"), !fits);
            }
        }
    }

    #[test]
    fn the_tap_picker_lists_every_catalog_tap_with_its_hole() {
        let taps: Vec<serde_json::Value> = serde_json::from_str(&catalog_taps_json()).unwrap();
        assert_eq!(taps.len(), 9);
        let elysian = taps
            .iter()
            .find(|t| t["id"] == "tap.abi.elysian-kitchen-mixer")
            .unwrap();
        assert_eq!(elysian["hole"], 35.0);
        assert_eq!(elysian["max_top"], 30.0);
    }

    #[test]
    fn kept_offcuts_read_from_the_apps_store() {
        assert!(offcuts("").unwrap().is_empty());
        let o = offcuts(
            r#"[{"board":"Generic","thickness":16.0,"length":900.0,"width":600.0,"grained":false}]"#,
        )
        .unwrap();
        assert_eq!(o[0].width, 600.0);
        assert!(offcuts("not json").is_err());
    }

    #[test]
    fn a_job_quotes_and_its_customer_quote_has_a_line_per_item() {
        let catalog = concat!(env!("CARGO_MANIFEST_DIR"), "/../../catalog").to_string();
        let items = vec![
            new_cabinet("B01".into(), "base".into()).unwrap(),
            r#"{"type":"filler","id":"F01","width":50}"#.to_string(),
            new_cabinet("W01".into(), "wall".into()).unwrap(),
        ];
        let prices = r#"{"boards":{"Generic":20.0},"labour_per_hour":70.0,"edge_tape_per_m":1.0}"#;
        let q = job_quote(
            job(&items),
            catalog.clone(),
            4.4,
            10.0,
            false,
            String::new(),
            prices.into(),
        )
        .unwrap();
        assert!(q.total > 0.0);
        assert!(
            q.lines
                .iter()
                .any(|l| l.section == "board" && l.key == "Generic")
        );
        let pdf = customer_quote_pdf(
            job(&items),
            catalog,
            "Kitchen".into(),
            4.4,
            10.0,
            false,
            String::new(),
            prices.into(),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&pdf);
        for id in ["B01", "F01", "W01"] {
            assert!(text.contains(id), "{id}");
        }
    }

    #[test]
    fn a_shaker_doors_pieces_all_swing_about_its_hinge_line() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.door_style = cabinet_core::model::DoorStyle::Shaker;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let door: Vec<&PanelBox> = sum
            .panels
            .iter()
            .filter(|p| p.name.starts_with("B01.Door1"))
            .collect();
        // Five pieces and the handle.
        assert_eq!(door.len(), 6);
        let left = door.iter().map(|p| p.x).fold(f64::MAX, f64::min);
        for p in door {
            assert_eq!((p.hinged.as_str(), p.hinge_x), ("left", left), "{}", p.name);
        }
        assert!(
            sum.panels
                .iter()
                .filter(|p| p.role == "Left side")
                .all(|p| p.hinged.is_empty())
        );
    }

    #[test]
    fn a_shaker_rail_is_drawn_between_its_stiles() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.door_style = cabinet_core::model::DoorStyle::Shaker;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let piece = |name: &str| sum.panels.iter().find(|p| p.name == name).unwrap();
        let (left, right) = (piece("B01.Door1Stile1"), piece("B01.Door1Stile2"));
        for rail in ["B01.Door1Rail1", "B01.Door1Rail2"] {
            let rail = piece(rail);
            assert!(
                (rail.x - (left.x + left.width)).abs() < 1e-6,
                "{}",
                rail.name
            );
            assert!(
                (rail.x + rail.width - right.x).abs() < 1e-6,
                "{}",
                rail.name
            );
        }
    }

    #[test]
    fn a_shaker_drawer_front_slides_out_whole_with_its_drawer() {
        let mut cab = Cabinet::new("D01", cabinet_core::CabinetKind::DrawerBank);
        cab.standard.door_style = cabinet_core::model::DoorStyle::Shaker;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let front: Vec<&PanelBox> = sum
            .panels
            .iter()
            .filter(|p| p.name.contains(".DrawerFront"))
            .collect();
        assert!(front.iter().any(|p| p.role == "Frame stile"));
        assert!(front.iter().any(|p| p.role == "Drawer handle"));
        assert!(
            front.iter().all(|p| p.slides),
            "every piece of the front goes"
        );
        // The carcass stays where it is.
        assert!(
            sum.panels
                .iter()
                .filter(|p| p.role == "Left side" || p.role == "Bottom")
                .all(|p| !p.slides)
        );
    }

    #[test]
    fn an_arched_door_tells_the_viewport_its_arch() {
        let mut cab = Cabinet::new("W01", cabinet_core::CabinetKind::Wall);
        cab.arched_top = 60.0;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let door = sum.panels.iter().find(|p| p.role == "Door").unwrap();
        assert_eq!(door.arch.len(), 3);
        let top = door.arch[1] + door.arch[2];
        assert!((top - (door.z + door.height)).abs() < 1e-6);
    }

    #[test]
    fn notched_sides_carry_their_notch_once_each() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.toe_kick = cabinet_core::model::ToeKick::IntegratedNotch;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let sides: Vec<&PanelBox> = sum
            .panels
            .iter()
            .filter(|p| p.role.ends_with("side"))
            .collect();
        assert_eq!(sides.len(), 2);
        let s = &cab.standard;
        for p in sides {
            assert_eq!(p.z, 0.0);
            // From the front and the floor, back to the setback and up to the kick's top.
            assert_eq!(
                (p.rebate[1], p.rebate[2], p.rebate[4], p.rebate[5]),
                (0.0, 0.0, s.toe_kick_setback, s.toe_kick_height)
            );
        }
        assert!(
            sum.panels
                .iter()
                .filter(|p| !p.role.ends_with("side"))
                .all(|p| p.rebate.is_empty())
        );
    }

    /// WF-4: an edge pull is drawn as a lip centred on the top edge of each door and drawer
    /// front, and on the bottom of a wall door.
    #[test]
    fn edge_pulls_are_drawn_on_the_gripping_edge() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.handle_place = cabinet_core::model::HandlePlace::EdgePull;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let door = sum.panels.iter().find(|p| p.name == "B01.Door1").unwrap();
        let pull = sum
            .panels
            .iter()
            .find(|p| p.name == "B01.Door1.Handle")
            .unwrap();
        // On the door's top edge, centred, proud of its face.
        assert_eq!(pull.z + pull.height, door.z + door.height);
        assert!((pull.x + pull.width / 2.0 - (door.x + door.width / 2.0)).abs() < 1e-9);
        assert!(pull.y < door.y);
        let mut wall = Cabinet::new("W01", cabinet_core::CabinetKind::Wall);
        wall.standard.handle_place = cabinet_core::model::HandlePlace::EdgePull;
        let sum = summary(cabinet_core::build_cabinet(&wall).unwrap());
        let door = sum.panels.iter().find(|p| p.name == "W01.Door1").unwrap();
        let pull = sum
            .panels
            .iter()
            .find(|p| p.name == "W01.Door1.Handle")
            .unwrap();
        assert_eq!(pull.z, door.z);
        let mut bank = Cabinet::new("D01", cabinet_core::CabinetKind::DrawerBank);
        bank.standard.handle_place = cabinet_core::model::HandlePlace::EdgePull;
        let sum = summary(cabinet_core::build_cabinet(&bank).unwrap());
        let pulls: Vec<_> = sum
            .panels
            .iter()
            .filter(|p| p.role == "Drawer handle")
            .collect();
        assert_eq!(pulls.len(), 3);
        for pull in pulls {
            let front = sum
                .panels
                .iter()
                .find(|p| pull.name == format!("{}.Handle", p.name))
                .unwrap();
            assert_eq!(pull.z + pull.height, front.z + front.height);
        }
    }

    /// WF-4: a routed finger pull is a rebate along the door's gripping edge, at its back.
    #[test]
    fn a_finger_pull_is_a_rebate_along_the_fronts_edge() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.handle_place = cabinet_core::model::HandlePlace::FingerPull;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let door = sum.panels.iter().find(|p| p.name == "B01.Door1").unwrap();
        assert_eq!(door.rebate.len(), 6);
        // Across the door's width, at its top, from its back face.
        assert_eq!(
            (door.rebate[0], door.rebate[3]),
            (door.x, door.x + door.width)
        );
        assert_eq!(door.rebate[5], door.z + door.height);
        assert_eq!(door.rebate[4], door.y + door.depth);
    }

    /// BENCH-9: the job keeps its appliance library; a job without one opens with ours.
    #[test]
    fn the_appliance_library_keeps_in_the_job_file() {
        let standard = serde_json::to_string(&ConstructionStandard::default()).unwrap();
        let fresh = project_json(
            "Kitchen".into(),
            standard.clone(),
            Vec::new(),
            Vec::new(),
            String::new(),
        )
        .unwrap();
        let opened = open_project(fresh).unwrap();
        assert_eq!(opened.appliances_json, default_appliances_json());
        let mut library: Vec<cabinet_core::run::Appliance> =
            serde_json::from_str(&opened.appliances_json).unwrap();
        library[0].name = "Franke 820".into();
        library[0].corner_radius = 25.0;
        let json = serde_json::to_string(&library).unwrap();
        let file = project_json(
            "Kitchen".into(),
            standard,
            Vec::new(),
            Vec::new(),
            json.clone(),
        )
        .unwrap();
        assert_eq!(open_project(file).unwrap().appliances_json, json);
    }

    #[test]
    fn a_benchtop_item_builds_over_the_run_and_keeps_in_the_job_file() {
        let top = r#"{"type":"benchtop","id":"BT01","thickness":33,"front_overhang":20}"#;
        let items = vec![
            new_cabinet("B01".into(), "base".into()).unwrap(),
            new_cabinet("B02".into(), "base".into()).unwrap(),
            top.to_string(),
        ];
        let built = build_job(job(&items));
        let panels = &built[2].summary.as_ref().unwrap().panels;
        assert_eq!(panels.len(), 1);
        assert_eq!(panels[0].role, "Benchtop");
        assert!((panels[0].width - 1200.0).abs() < 1e-9);
        let standard = serde_json::to_string(&parse(&items[0]).unwrap().standard).unwrap();
        let file = project_json(
            "Kitchen".into(),
            standard,
            items.clone(),
            Vec::new(),
            String::new(),
        )
        .unwrap();
        let back = open_project(file).unwrap();
        assert_eq!(back.items_json.len(), 3);
        assert!(back.items_json[2].contains("benchtop"));
        assert!(
            cut_list_rows(job(&items))
                .unwrap()
                .iter()
                .any(|r| r.description == "Benchtop")
        );
    }

    /// The app writes a cornice like this; it keeps in the job file.
    #[test]
    fn a_cornice_item_builds_over_the_tall_cabinets() {
        let cornice =
            r#"{"id":"CO01","type":"moulding","kind":"cornice","height":60,"returns":true}"#;
        let items = vec![
            new_cabinet("T01".into(), "tall".into()).unwrap(),
            new_cabinet("T02".into(), "tall".into()).unwrap(),
            cornice.to_string(),
        ];
        let built = build_job(job(&items));
        let panels = &built[2].summary.as_ref().unwrap().panels;
        assert_eq!(panels.len(), 3);
        assert!(panels.iter().all(|p| p.role == "Cornice"));
        let standard = serde_json::to_string(&parse(&items[0]).unwrap().standard).unwrap();
        let file = project_json(
            "Kitchen".into(),
            standard,
            items.clone(),
            Vec::new(),
            String::new(),
        )
        .unwrap();
        let back = open_project(file).unwrap();
        assert!(back.items_json[2].contains("moulding"));
    }

    /// The app writes an oven tower's stacked fronts like this.
    #[test]
    fn a_stacked_front_reads_from_the_apps_json() {
        let mut cab: serde_json::Value =
            serde_json::from_str(&new_cabinet("T01".into(), "tall".into()).unwrap()).unwrap();
        cab["adjustable_shelves"] = 0.into();
        cab["fronts"] = serde_json::json!({"type": "stack", "sections": [
            {"type": "drawers", "count": 2, "height": 0},
            {"type": "niche", "height": 600},
            {"type": "door", "hinge_side": "left", "height": 0}
        ]});
        let sum = build(cab.to_string()).unwrap();
        assert_eq!(
            sum.panels
                .iter()
                .filter(|p| p.role == "Drawer front")
                .count(),
            2
        );
        assert_eq!(sum.panels.iter().filter(|p| p.role == "Door").count(), 1);
    }

    /// STYLE-3: a door's handle is drawn standing off its front face, swinging with the door.
    #[test]
    fn handles_are_drawn_off_the_front_and_swing_with_it() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.handle_finish = cabinet_core::model::HandleFinish::Black;
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let door = sum.panels.iter().find(|p| p.name == "B01.Door1").unwrap();
        let h = sum
            .panels
            .iter()
            .find(|p| p.name == "B01.Door1.Handle")
            .unwrap();
        assert_eq!(h.role, "Handle");
        assert_eq!(h.board, "handle:matt black");
        assert_eq!(
            (h.hinged.as_str(), h.hinge_x),
            (door.hinged.as_str(), door.hinge_x)
        );
        assert!((h.y + h.depth - door.y).abs() < 1e-9, "on the front face");
        assert!((h.height - (128.0 + 30.0)).abs() < 1e-9);
    }

    /// ABI-2: a measured finish colour reaches the viewport as `#RRGGBB` on the handle's board.
    #[test]
    fn an_abi_finish_colour_is_drawn_on_the_handle() {
        let mut cab = Cabinet::new("B01", cabinet_core::CabinetKind::Base);
        cab.standard.handle_range = cabinet_core::model::HandleRange::Abi;
        cab.standard.handle_style = "handle.abi.tezra-220.brushed-brass".into();
        let sum = summary(cabinet_core::build_cabinet(&cab).unwrap());
        let h = sum
            .panels
            .iter()
            .find(|p| p.name == "B01.Door1.Handle")
            .unwrap();
        assert_eq!(h.board, "handle:#CA9A3A");
        assert!((h.height - (192.0 + 30.0)).abs() < 1e-6, "{}", h.height);
        // ABI-3: the same panel carries its model's article and placement, so the viewport can
        // draw the supplier's mesh where it drew the bar. The origin is the handle's face point.
        assert_eq!(h.mesh, "ABI-TEZRA-220");
        assert_eq!(h.mesh_transform.len(), 12);
        let door = sum.panels.iter().find(|p| p.name == "B01.Door1").unwrap();
        let holes = cabinet_core::build_cabinet(&cab)
            .unwrap()
            .operations
            .iter()
            .filter_map(|o| match o {
                cabinet_core::part::Operation::Bore {
                    part,
                    at,
                    purpose: cabinet_core::part::BorePurpose::HandleScrew,
                    ..
                } if part == "B01.Door1" => Some(*at),
                _ => None,
            })
            .collect::<Vec<_>>();
        let mid_z = (holes[0].z + holes[1].z) / 2.0;
        let x = holes[0].x;
        // The model's origin is the handle's face point: the screw line on the door's front face.
        assert!((h.mesh_transform[3] - x).abs() < 0.5);
        assert!(
            (h.mesh_transform[7] - door.y).abs() < 0.5,
            "{}",
            h.mesh_transform[7]
        );
        assert!((h.mesh_transform[11] - mid_z).abs() < 0.5);
    }

    /// ABI-3: the picker's records, and a chosen finish quoting at its list price.
    #[test]
    fn abi_handle_records_list_the_catalog_and_quote_their_list_price() {
        let all = abi_handles();
        assert!(all.len() >= 160, "{}", all.len());
        let tezra = all
            .iter()
            .find(|h| h.id == "handle.abi.tezra-220.brushed-brass")
            .unwrap();
        assert_eq!(tezra.article, "ABI-TEZRA-220");
        assert!((tezra.length - 220.0).abs() < 1e-9 && !tezra.knob);
        assert!((tezra.centres - 192.0).abs() < 1e-9 && tezra.screws == 2);
        assert_eq!(tezra.sku, 15021);
        assert!((tezra.price_aud - 64.9).abs() < 1e-9);
        assert_eq!(tezra.colour, "#CA9A3A");
        // Every finish has a colour: from its BIM model or ABI's own swatch.
        assert!(all.iter().all(|h| !h.colour.is_empty()));
        assert!(!all.iter().any(|h| h.variant.contains("to verify")));

        let mut cab = parse(&new_cabinet("B01".into(), "base".into()).unwrap()).unwrap();
        cab.standard.handle_range = cabinet_core::model::HandleRange::Abi;
        cab.standard.handle_style = "handle.abi.tezra-220.brushed-brass".into();
        let items = vec![serde_json::to_string(&cab).unwrap()];
        let catalog = concat!(env!("CARGO_MANIFEST_DIR"), "/../../catalog").to_string();
        let q = job_quote(
            job(&items),
            catalog,
            4.4,
            10.0,
            false,
            String::new(),
            String::new(),
        )
        .unwrap();
        let line = q
            .lines
            .iter()
            .find(|l| l.key == "handle.abi.tezra-220.brushed-brass")
            .unwrap();
        assert_eq!(line.unit_price, Some(64.9), "{}", line.description);
        assert!(
            line.description.contains("SKU 15021"),
            "{}",
            line.description
        );
    }
}
