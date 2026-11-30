// SPDX-License-Identifier: MIT OR Apache-2.0
//! Phase 3: names, ghosts, order, bounding boxes and depths.
use std::collections::{BTreeSet, HashMap};

use rectilis_geom::{Point, Rect};
use rectilis_oasis::OasisError;

use super::scan::Scanned;
use super::spill::{SpillReader, for_each_instance};
use crate::error::IndexError;
use crate::model::{Placement, Rep, rep_bbox};
use crate::source::CellName;

type Result<T> = std::result::Result<T, IndexError>;

pub(super) struct Hier {
    /// Defined cells in source order, then ghost cells by name.
    pub names: Vec<String>,
    pub defined: usize,
    /// Per chunk, the global cell id of each local child id.
    pub chunk_map: Vec<Vec<u32>>,
    pub bbox: Vec<Option<Rect>>,
    pub depth: Vec<u32>,
    pub tops: Vec<u32>,
}

impl Hier {
    pub fn is_ghost(&self, id: u32) -> bool {
        id as usize >= self.defined
    }
}

/// The box of one placement of an instance in its parent, and of the whole repetition, given the
/// child's box. A child with no box (a ghost, or a cell with no geometry) occupies the placement
/// point.
pub(super) fn instance_boxes(
    child: Option<&Rect>,
    placement: &Placement,
    rep: Option<&Rep>,
) -> Option<(Rect, Rect)> {
    let base = match child {
        Some(b) => placement.transform(Point::new(0, 0)).apply_rect(b)?,
        None => Rect {
            min: placement.at,
            max: placement.at,
        },
    };
    Some((base, rep_bbox(&base, rep)?))
}

/// The box an instance occupies in its parent, repetition included.
pub(super) fn instance_bbox(
    child: Option<&Rect>,
    placement: &Placement,
    rep: Option<&Rep>,
) -> Option<Rect> {
    instance_boxes(child, placement, rep).map(|(_, all)| all)
}

fn bad_number(what: &'static str, offset: u64) -> IndexError {
    OasisError::InvalidValue { offset, what }.into()
}

pub(super) fn resolve(
    scanned: &Scanned,
    cancel: Option<&crate::model::CancelFlag>,
) -> Result<Hier> {
    let numbers: HashMap<u64, &str> = scanned
        .cell_numbers
        .iter()
        .map(|(name, n)| (*n, name.as_str()))
        .collect();
    let mut names: Vec<String> = Vec::with_capacity(scanned.cells.len());
    for c in &scanned.cells {
        names.push(match &c.name {
            CellName::Name(s) => s.clone(),
            CellName::Number(n) => numbers
                .get(n)
                .ok_or_else(|| {
                    bad_number(
                        "cell name number is not in the cellname table",
                        c.range.start,
                    )
                })?
                .to_string(),
        });
    }
    let defined = names.len();
    let mut ids: HashMap<&str, u32> = HashMap::with_capacity(defined);
    for (i, n) in names.iter().enumerate() {
        if ids.insert(n.as_str(), i as u32).is_some() {
            return Err(IndexError::DuplicateCell(n.clone()));
        }
    }

    let local_name = |c: &'_ CellName| -> Result<String> {
        match c {
            CellName::Name(s) => Ok(s.clone()),
            CellName::Number(n) => numbers.get(n).map(|s| s.to_string()).ok_or_else(|| {
                bad_number("placement names a cell number not in the cellname table", 0)
            }),
        }
    };
    let mut ghosts: BTreeSet<String> = BTreeSet::new();
    for name in &scanned.listed_only {
        if !ids.contains_key(name.as_str()) {
            ghosts.insert(name.clone());
        }
    }
    let mut resolved: Vec<Vec<String>> = Vec::with_capacity(scanned.chunks.len());
    for locals in &scanned.chunks {
        let mut v = Vec::with_capacity(locals.len());
        for c in locals {
            let name = local_name(c)?;
            if !ids.contains_key(name.as_str()) {
                ghosts.insert(name.clone());
            }
            v.push(name);
        }
        resolved.push(v);
    }
    let ghost_ids: HashMap<&str, u32> = ghosts
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), (defined + i) as u32))
        .collect();
    let chunk_map: Vec<Vec<u32>> = resolved
        .iter()
        .map(|v| {
            v.iter()
                .map(|n| {
                    ids.get(n.as_str())
                        .or_else(|| ghost_ids.get(n.as_str()))
                        .copied()
                        .expect("every referenced name is defined or a ghost")
                })
                .collect()
        })
        .collect();
    drop(ghost_ids);
    drop(resolved);
    drop(ids);
    let total = defined + ghosts.len();
    names.extend(ghosts);

    let children: Vec<Vec<u32>> = scanned
        .cells
        .iter()
        .map(|c| {
            let map = &chunk_map[c.chunk as usize];
            let mut v: Vec<u32> = c.children.iter().map(|&l| map[l as usize]).collect();
            v.sort_unstable();
            v.dedup();
            v
        })
        .collect();

    // Children before parents; a cell met again while still open is on a cycle.
    let mut state = vec![0u8; defined];
    let mut order: Vec<usize> = Vec::with_capacity(defined);
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for root in 0..defined {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some(&(c, i)) = stack.last() {
            if let Some(&child) = children[c].get(i) {
                stack.last_mut().expect("stack is not empty").1 += 1;
                let child = child as usize;
                if child >= defined {
                    continue;
                }
                match state[child] {
                    0 => {
                        state[child] = 1;
                        stack.push((child, 0));
                    }
                    1 => return Err(IndexError::CycleDetected(names[child].clone())),
                    _ => {}
                }
            } else {
                state[c] = 2;
                order.push(c);
                stack.pop();
            }
        }
    }

    let mut reader = SpillReader::default();
    let mut bbox: Vec<Option<Rect>> = vec![None; total];
    let mut depth = vec![0u32; total];
    let mut ticks = 0u32;
    for &c in &order {
        super::check_cancel(cancel)?;
        let s = &scanned.cells[c];
        let mut b = s.own_bbox;
        if s.instance_count > 0 {
            let map = &chunk_map[s.chunk as usize];
            for_each_instance(
                &mut reader,
                &scanned.spills[s.chunk as usize],
                s.spill.clone(),
                &mut |inst| {
                    ticks = ticks.wrapping_add(1);
                    if ticks.is_multiple_of(65_536) {
                        super::check_cancel(cancel)?;
                    }
                    let g = map[inst.child as usize] as usize;
                    if let Some(child) = bbox[g] {
                        let r = instance_bbox(Some(&child), &inst.placement, inst.rep.as_ref())
                            .ok_or_else(|| IndexError::CoordinateOverflow {
                                cell: names[c].clone(),
                            })?;
                        b = Some(b.map_or(r, |x| x.union(&r)));
                    }
                    Ok(())
                },
            )?;
        }
        bbox[c] = b;
        depth[c] = children[c]
            .iter()
            .filter(|&&ch| (ch as usize) < defined)
            .map(|&ch| depth[ch as usize] + 1)
            .max()
            .unwrap_or(0);
    }

    let mut referenced = vec![false; total];
    for v in &children {
        for &ch in v {
            referenced[ch as usize] = true;
        }
    }
    let mut tops: Vec<u32> = (0..defined as u32)
        .filter(|&i| !referenced[i as usize])
        .collect();
    tops.sort_by(|&a, &b| names[a as usize].cmp(&names[b as usize]));

    Ok(Hier {
        names,
        defined,
        chunk_map,
        bbox,
        depth,
        tops,
    })
}
