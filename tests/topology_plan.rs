// Compile the same planner used by the native topology transaction without
// making any Windows display calls. These run on both Linux and Windows.
#[path = "../src/topology_plan.rs"]
mod topology_plan;
use topology_plan::*;

fn source(id: u32) -> RouteId {
    RouteId {
        adapter_high: 0,
        adapter_low: 1,
        id,
    }
}

fn device(
    id: &str,
    target: u32,
    internal: bool,
    active: Option<u32>,
    routes: &[u32],
) -> TopologyDevice {
    TopologyDevice {
        id: id.into(),
        name: "Same model name".into(),
        internal,
        target: source(target + 100),
        active_source: active.map(source),
        possible_sources: routes.iter().copied().map(source).collect(),
    }
}

fn inventory() -> TopologyInventory {
    TopologyInventory {
        devices: vec![
            device("Laptop", 1, true, Some(1), &[1, 2]),
            device("Desk", 2, false, Some(2), &[1, 2, 3]),
            device("Travel", 3, false, None, &[1, 3]),
        ],
    }
}

fn expected(routes: &[(&str, u32)]) -> TopologyPlan {
    TopologyPlan {
        active: routes
            .iter()
            .map(|(id, src)| (id.to_string(), source(*src)))
            .collect(),
    }
}

#[test]
fn extend_and_pause_preserve_unrelated_routes() {
    let mut inv = inventory();
    assert_eq!(
        plan(
            &inv,
            &TopologyAction::Extend {
                target: "Travel".into()
            }
        )
        .unwrap(),
        expected(&[("Desk", 2), ("Laptop", 1), ("Travel", 3)])
    );
    assert_eq!(
        plan(
            &inv,
            &TopologyAction::Pause {
                target: "Laptop".into()
            }
        )
        .unwrap(),
        expected(&[("Desk", 2)])
    );
    assert_eq!(
        plan(
            &inv,
            &TopologyAction::Extend {
                target: "Desk".into()
            }
        )
        .unwrap(),
        expected(&[("Desk", 2), ("Laptop", 1)])
    );
    inv.devices[2].possible_sources = vec![source(1), source(2)];
    assert!(
        plan(
            &inv,
            &TopologyAction::Extend {
                target: "Travel".into()
            }
        )
        .is_err()
    );
    // Global extension may reassign other targets, whereas a per-target
    // request must either leave others alone or refuse.
    assert_eq!(
        plan(&inv, &TopologyAction::ExtendAll).unwrap(),
        expected(&[("Desk", 3), ("Laptop", 1), ("Travel", 2)])
    );
}

#[test]
fn duplicate_only_exact_reported_source_then_extend_the_clone() {
    let mut inv = inventory();
    let duplicate = TopologyAction::Duplicate {
        target: "Travel".into(),
        from: "Laptop".into(),
    };
    assert_eq!(
        plan(&inv, &duplicate).unwrap(),
        expected(&[("Desk", 2), ("Laptop", 1), ("Travel", 1)])
    );
    inv.devices[2].active_source = Some(source(1));
    assert_eq!(
        plan(
            &inv,
            &TopologyAction::Extend {
                target: "Travel".into()
            }
        )
        .unwrap(),
        expected(&[("Desk", 2), ("Laptop", 1), ("Travel", 3)])
    );
    assert_eq!(
        plan(
            &inv,
            &TopologyAction::Pause {
                target: "Travel".into()
            }
        )
        .unwrap(),
        expected(&[("Desk", 2), ("Laptop", 1)])
    );
    // Same numeric ID on another adapter is not the source of Laptop.
    inv.devices[2].active_source = None;
    inv.devices[2].possible_sources[0].adapter_low = 2;
    assert!(plan(&inv, &duplicate).is_err());
    // Cross-adapter target is acceptable if exact source path was enumerated.
    inv.devices[2].target.adapter_low = 2;
    inv.devices[2].possible_sources.push(source(1));
    assert!(plan(&inv, &duplicate).is_ok());
}

#[test]
fn never_disable_last_screen_or_duplicate_from_inactive_or_self() {
    let mut inv = inventory();
    inv.devices[1].active_source = None;
    assert!(
        plan(
            &inv,
            &TopologyAction::Pause {
                target: "Laptop".into()
            }
        )
        .is_err()
    );
    for from in ["Laptop", "Desk", "Missing"] {
        assert!(
            plan(
                &inv,
                &TopologyAction::Duplicate {
                    target: "Laptop".into(),
                    from: from.into()
                }
            )
            .is_err()
        );
    }
    assert!(
        plan(
            &inv,
            &TopologyAction::Pause {
                target: "Missing".into()
            }
        )
        .is_err()
    );
    assert!(
        plan(
            &inv,
            &TopologyAction::Extend {
                target: "Missing".into()
            }
        )
        .is_err()
    );
}

#[test]
fn projections_include_only_the_intended_connected_targets() {
    let mut inv = inventory();
    assert_eq!(
        plan(&inv, &TopologyAction::PcOnly).unwrap(),
        expected(&[("Laptop", 1)])
    );
    assert_eq!(
        plan(&inv, &TopologyAction::ExternalOnly).unwrap(),
        expected(&[("Desk", 2), ("Travel", 1)])
    );
    assert_eq!(
        plan(&inv, &TopologyAction::ExtendAll).unwrap(),
        expected(&[("Desk", 2), ("Laptop", 1), ("Travel", 3)])
    );
    inv.devices[0].internal = false;
    assert!(plan(&inv, &TopologyAction::PcOnly).is_err());
    for d in &mut inv.devices {
        d.internal = true;
    }
    assert!(plan(&inv, &TopologyAction::ExternalOnly).is_err());
}

#[test]
fn ambiguous_or_incomplete_inventory_is_rejected_before_planning() {
    let mut inv = inventory();
    inv.devices[2].id = "laptop".into();
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv = inventory();
    inv.devices[2].target = inv.devices[0].target;
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv = inventory();
    inv.devices[0].possible_sources = vec![source(2)];
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv = inventory();
    inv.devices[2].possible_sources.push(source(1));
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv = inventory();
    inv.devices[2].id.clear();
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv = inventory();
    for d in &mut inv.devices {
        d.active_source = None;
    }
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv = inventory();
    inv.devices[2].possible_sources.clear();
    assert!(
        plan(
            &inv,
            &TopologyAction::Extend {
                target: "Travel".into()
            }
        )
        .is_err()
    );
    assert!(plan(&inv, &TopologyAction::PcOnly).is_ok());
    inv = inventory();
    inv.devices[2].possible_sources = (0..513).map(source).collect();
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
    inv.devices = (0..65)
        .map(|i| device(&i.to_string(), i, true, Some(i), &[i]))
        .collect();
    assert!(plan(&inv, &TopologyAction::ExtendAll).is_err());
}

#[test]
fn projections_match_non_greedy_assignments_and_ignore_inventory_order() {
    let inv = TopologyInventory {
        devices: vec![
            device("A", 1, false, Some(1), &[1, 2]),
            device("B", 2, false, Some(2), &[2, 3]),
            device("C", 3, false, None, &[1]),
        ],
    };
    let result = plan(&inv, &TopologyAction::ExtendAll).unwrap();
    assert_eq!(result, expected(&[("A", 2), ("B", 3), ("C", 1)]));
    let mut shuffled = inv;
    shuffled.devices.reverse();
    for d in &mut shuffled.devices {
        d.possible_sources.reverse();
    }
    assert_eq!(plan(&shuffled, &TopologyAction::ExtendAll).unwrap(), result);
}

#[test]
fn exhaustive_three_by_three_graphs_match_if_and_only_if_feasible() {
    // Every nonempty adjacency mask for three displays and three sources.
    // Include cloned, entirely distinct, and paused active assignments as
    // seeds, then compare with an independent brute-force reference.
    for masks in 0u32..512 {
        let routes: Vec<Vec<u32>> = (0..3)
            .map(|row| {
                (0..3)
                    .filter(|s| masks & (1 << (row * 3 + s)) != 0)
                    .collect()
            })
            .collect();
        if routes[0].is_empty() {
            continue;
        }
        let feasible = (0..3).any(|a| {
            routes[0].contains(&a)
                && (0..3).any(|b| {
                    b != a
                        && routes[1].contains(&b)
                        && (0..3).any(|c| c != a && c != b && routes[2].contains(&c))
                })
        });
        for second in std::iter::once(None).chain(routes[1].iter().copied().map(Some)) {
            for third in std::iter::once(None).chain(routes[2].iter().copied().map(Some)) {
                let inv = TopologyInventory {
                    devices: vec![
                        device("A", 1, true, Some(routes[0][0]), &routes[0]),
                        device("B", 2, false, second, &routes[1]),
                        device("C", 3, false, third, &routes[2]),
                    ],
                };
                let result = plan(&inv, &TopologyAction::ExtendAll);
                assert_eq!(
                    result.is_ok(),
                    feasible,
                    "graph {masks:b}, seeds {second:?}, {third:?}"
                );
                if let Ok(result) = result {
                    assert_eq!(result.active.len(), 3);
                    let sources: std::collections::BTreeSet<_> =
                        result.active.iter().map(|(_, src)| *src).collect();
                    assert_eq!(sources.len(), 3);
                    for (target, src) in result.active {
                        let d = inv.devices.iter().find(|d| d.id == target).unwrap();
                        assert!(d.possible_sources.contains(&src));
                    }
                }
            }
        }
    }
}
