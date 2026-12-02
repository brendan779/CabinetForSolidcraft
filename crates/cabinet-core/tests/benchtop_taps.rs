//! BENCH-15e: a catalog tap on a sink sets its hole, stands on the top where it's placed, and
//! warns when the top is too thick for its fixing or its spout misses the sink.
use cabinet_core::cad::cad_placements;
use cabinet_core::geom::Vec3;
use cabinet_core::part::{BorePurpose, Operation};
use cabinet_core::run::{Benchtop, Run, RunItem, build_run};
use cabinet_core::{Cabinet, CabinetKind, PartList};

const ELYSIAN: &str = "tap.abi.elysian-kitchen-mixer";

fn top_with(thickness: f64, cutout: serde_json::Value) -> PartList {
    let mut sink = Cabinet::new("S01", CabinetKind::Sink);
    sink.width = 900.0;
    let top: Benchtop = serde_json::from_value(
        serde_json::json!({"id": "BT1", "thickness": thickness, "cutouts": [cutout]}),
    )
    .unwrap();
    build_run(&Run {
        origin: Vec3::default(),
        items: vec![RunItem::Cabinet(Box::new(sink)), RunItem::Benchtop(top)],
    })
    .unwrap()
    .pop()
    .unwrap()
}

fn tap_hole(list: &PartList) -> (Vec3, f64) {
    list.operations
        .iter()
        .find_map(|o| match o {
            Operation::Bore {
                at,
                diameter,
                purpose: BorePurpose::TapHole,
                ..
            } => Some((*at, *diameter)),
            _ => None,
        })
        .expect("a tap hole")
}

fn sink(tap: &str, offset: f64) -> serde_json::Value {
    serde_json::json!({"over": "S01", "kind": "sink", "width": 1, "depth": 1,
        "product": "sink.abi.vienna-double-sink-760mm", "tap": tap, "tap_offset": offset})
}

#[test]
fn every_catalog_tap_has_its_hole_height_and_reach() {
    let taps: Vec<_> = cabinet_core::hardware::items()
        .iter()
        .filter(|h| h.kind == cabinet_catalog::HardwareKind::Tap)
        .collect();
    assert_eq!(taps.len(), 9);
    for t in taps {
        for p in ["hole_diameter", "height", "reach"] {
            assert!(t.param(p).is_ok_and(|v| v > 0.0), "{} has no {p}", t.id);
        }
    }
}

#[test]
fn a_chosen_tap_stands_on_the_top_at_its_hole_behind_the_sink() {
    let list = top_with(20.0, sink(ELYSIAN, 0.0));
    let (at, diameter) = tap_hole(&list);
    assert_eq!(diameter, 35.0);
    // Centred on the 900 sink cabinet.
    assert!((at.x - 450.0).abs() < 1e-6, "{at:?}");
    let top = list.part("BT1.Benchtop1").unwrap().bounds;
    let tap = list.hardware.iter().find(|h| h.item == ELYSIAN).unwrap();
    assert_eq!((tap.at.x, tap.at.y, tap.at.z), (at.x, at.y, top.max().z));
    let placed = cad_placements(&list);
    let p = placed.iter().find(|p| p.name == "BT1.Tap1").unwrap();
    assert_eq!(p.article, "ABI-TAP-ELYSIAN-KITCHEN-MIXER");
    assert!(list.warnings.is_empty(), "{:?}", list.warnings);
}

#[test]
fn a_tap_moved_along_the_sink_takes_its_hole_with_it() {
    let list = top_with(20.0, sink(ELYSIAN, 180.0));
    let (at, _) = tap_hole(&list);
    assert!((at.x - 630.0).abs() < 1e-6, "{at:?}");
    let tap = list.hardware.iter().find(|h| h.item == ELYSIAN).unwrap();
    assert!((tap.at.x - 630.0).abs() < 1e-6);
}

#[test]
fn a_top_thicker_than_the_taps_fixing_takes_is_warned() {
    // The Elysian mixer's fixing takes a top up to 30 mm (ABI's drawing).
    let list = top_with(40.0, sink(ELYSIAN, 0.0));
    assert!(
        list.warnings
            .iter()
            .any(|w| w.contains("fixes through tops up to 30 mm")),
        "{:?}",
        list.warnings
    );
}

#[test]
fn a_tap_hole_too_far_back_for_the_spout_is_warned() {
    let mut cutout = sink(ELYSIAN, 0.0);
    // Its spout reaches 188 mm: 300 mm behind the sink leaves it short of the bowl.
    cutout["tap_hole_behind"] = 300.into();
    let mut sink = Cabinet::new("S01", CabinetKind::Sink);
    sink.width = 900.0;
    sink.depth = 900.0;
    let top: Benchtop = serde_json::from_value(
        serde_json::json!({"id": "BT1", "thickness": 20, "depth": 940, "cutouts": [cutout]}),
    )
    .unwrap();
    let list = build_run(&Run {
        origin: Vec3::default(),
        items: vec![RunItem::Cabinet(Box::new(sink)), RunItem::Benchtop(top)],
    })
    .unwrap()
    .pop()
    .unwrap();
    assert!(
        list.warnings
            .iter()
            .any(|w| w.contains("short of the sink")),
        "{:?}",
        list.warnings
    );
}

#[test]
fn without_a_tap_the_hole_is_ours_and_nothing_stands_on_it() {
    let list = top_with(20.0, sink("", 0.0));
    let (_, diameter) = tap_hole(&list);
    assert_eq!(diameter, 35.0);
    assert!(!list.hardware.iter().any(|h| h.item.starts_with("tap.")));
}
