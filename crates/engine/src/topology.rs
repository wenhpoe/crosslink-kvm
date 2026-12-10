use crate::config::GridPos;
use crosslink_protocol::{Edge, ScreenInfo};
use std::collections::HashMap;

pub const HOST_NODE_ID: &str = "__host__";

#[derive(Debug, Clone)]
pub struct TopologyNode {
    pub device_id: String,
    pub pos: GridPos,
    pub screen: ScreenInfo,
}

#[derive(Debug, Default)]
pub struct TopologyMap {
    nodes: HashMap<String, TopologyNode>,
}

impl TopologyMap {
    pub fn new(host_screen: ScreenInfo) -> Self {
        let mut map = Self::default();
        map.nodes.insert(
            HOST_NODE_ID.to_string(),
            TopologyNode {
                device_id: HOST_NODE_ID.to_string(),
                pos: GridPos { x: 0, y: 0 },
                screen: host_screen,
            },
        );
        map
    }

    pub fn update_host_screen(&mut self, screen: ScreenInfo) {
        if let Some(node) = self.nodes.get_mut(HOST_NODE_ID) {
            node.screen = screen;
        }
    }

    pub fn upsert_client(
        &mut self,
        device_id: String,
        screen: ScreenInfo,
        saved_pos: Option<GridPos>,
    ) -> GridPos {
        let pos = match saved_pos {
            Some(p) if p != GridPos { x: 0, y: 0 } && !self.is_occupied_by_other(&device_id, p) => {
                p
            }
            _ => self.find_open_slot(&device_id),
        };
        self.nodes.insert(
            device_id.clone(),
            TopologyNode {
                device_id,
                pos,
                screen,
            },
        );
        pos
    }

    pub fn remove_client(&mut self, device_id: &str) {
        if device_id != HOST_NODE_ID {
            self.nodes.remove(device_id);
        }
    }

    pub fn set_client_position(&mut self, device_id: &str, target: GridPos) -> Option<GridPos> {
        if device_id == HOST_NODE_ID || target == (GridPos { x: 0, y: 0 }) {
            return None;
        }
        let current_pos = self.nodes.get(device_id)?.pos;
        // If another peer occupies `target`, swap positions cleanly.
        let occupant = self
            .nodes
            .values()
            .find(|n| n.device_id != device_id && n.pos == target)
            .map(|n| n.device_id.clone());

        if let Some(other_id) = occupant {
            if let Some(other) = self.nodes.get_mut(&other_id) {
                other.pos = current_pos;
            }
        }
        if let Some(node) = self.nodes.get_mut(device_id) {
            node.pos = target;
        }
        Some(target)
    }

    pub fn update_client_screen(&mut self, device_id: &str, screen: ScreenInfo) {
        if let Some(node) = self.nodes.get_mut(device_id) {
            node.screen = screen;
        }
    }

    pub fn get(&self, device_id: &str) -> Option<&TopologyNode> {
        self.nodes.get(device_id)
    }

    pub fn neighbor_of(&self, device_id: &str, edge: Edge) -> Option<&TopologyNode> {
        let cur = self.nodes.get(device_id)?;
        let (dx, dy) = match edge {
            Edge::Left => (-1, 0),
            Edge::Right => (1, 0),
            Edge::Top => (0, -1),
            Edge::Bottom => (0, 1),
        };
        let next = GridPos {
            x: cur.pos.x + dx,
            y: cur.pos.y + dy,
        };
        self.nodes.values().find(|n| n.pos == next)
    }

    pub fn all_positions(&self) -> HashMap<String, GridPos> {
        self.nodes
            .iter()
            .filter(|(k, _)| k.as_str() != HOST_NODE_ID)
            .map(|(k, v)| (k.clone(), v.pos))
            .collect()
    }

    fn is_occupied_by_other(&self, device_id: &str, pos: GridPos) -> bool {
        self.nodes
            .values()
            .any(|n| n.device_id != device_id && n.pos == pos)
    }

    fn find_open_slot(&self, device_id: &str) -> GridPos {
        let candidates = [
            GridPos { x: 1, y: 0 },
            GridPos { x: -1, y: 0 },
            GridPos { x: 0, y: -1 },
            GridPos { x: 0, y: 1 },
            GridPos { x: 2, y: 0 },
            GridPos { x: -2, y: 0 },
            GridPos { x: 1, y: -1 },
            GridPos { x: -1, y: -1 },
        ];
        for c in candidates {
            if !self.is_occupied_by_other(device_id, c) {
                return c;
            }
        }
        GridPos { x: 1, y: 1 }
    }
}

/// Detect whether local cursor `(x, y)` is touching a boundary edge of `screen`,
/// respecting `corner_dead_zone_px` so reaching for window close buttons doesn't
/// trigger unintended switches.
pub fn detect_edge_hit(
    screen: &ScreenInfo,
    x: i32,
    y: i32,
    corner_dead_zone_px: i32,
) -> Option<(Edge, f32)> {
    let min_x = screen.virtual_x;
    let min_y = screen.virtual_y;
    let max_x = screen.virtual_x + (screen.virtual_width - 1).max(1);
    let max_y = screen.virtual_y + (screen.virtual_height - 1).max(1);
    let dz = corner_dead_zone_px.max(0);

    let in_vertical_span = y >= min_y + dz && y <= max_y - dz;
    let in_horizontal_span = x >= min_x + dz && x <= max_x - dz;

    if x <= min_x && in_vertical_span {
        let norm = ((y - min_y) as f32 / (screen.virtual_height.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Left, norm));
    }
    if x >= max_x && in_vertical_span {
        let norm = ((y - min_y) as f32 / (screen.virtual_height.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Right, norm));
    }
    if y <= min_y && in_horizontal_span {
        let norm = ((x - min_x) as f32 / (screen.virtual_width.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Top, norm));
    }
    if y >= max_y && in_horizontal_span {
        let norm = ((x - min_x) as f32 / (screen.virtual_width.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Bottom, norm));
    }
    None
}

/// Compute safe re-entry cursor coordinates slightly inset from `edge` so returning
/// to Host doesn't immediately re-trigger the same edge.
pub fn reentry_coords(screen: &ScreenInfo, edge: Edge, normalized_pos: f32) -> (i32, i32) {
    let inset = 8;
    let t = normalized_pos.clamp(0.04, 0.96);
    let min_x = screen.virtual_x;
    let min_y = screen.virtual_y;
    let max_x = screen.virtual_x + (screen.virtual_width - 1).max(1);
    let max_y = screen.virtual_y + (screen.virtual_height - 1).max(1);

    match edge {
        Edge::Left => (
            min_x + inset,
            min_y + (screen.virtual_height as f32 * t) as i32,
        ),
        Edge::Right => (
            max_x - inset,
            min_y + (screen.virtual_height as f32 * t) as i32,
        ),
        Edge::Top => (
            min_x + (screen.virtual_width as f32 * t) as i32,
            min_y + inset,
        ),
        Edge::Bottom => (
            min_x + (screen.virtual_width as f32 * t) as i32,
            max_y - inset,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_neighbors_and_swapping() {
        let mut topo = TopologyMap::new(ScreenInfo::default());
        let p1 = topo.upsert_client("mac".into(), ScreenInfo::default(), None);
        assert_eq!(p1, GridPos { x: 1, y: 0 });
        let p2 = topo.upsert_client("linux".into(), ScreenInfo::default(), None);
        assert_eq!(p2, GridPos { x: -1, y: 0 });

        assert_eq!(
            topo.neighbor_of(HOST_NODE_ID, Edge::Right).unwrap().device_id,
            "mac"
        );
        assert_eq!(
            topo.neighbor_of("mac", Edge::Left).unwrap().device_id,
            HOST_NODE_ID
        );

        // Swap mac to Left; linux should automatically swap to Right.
        topo.set_client_position("mac", GridPos { x: -1, y: 0 });
        assert_eq!(
            topo.neighbor_of(HOST_NODE_ID, Edge::Left).unwrap().device_id,
            "mac"
        );
        assert_eq!(
            topo.neighbor_of(HOST_NODE_ID, Edge::Right).unwrap().device_id,
            "linux"
        );
    }

    #[test]
    fn corner_dead_zone_prevents_accidental_close_button_switch() {
        let screen = ScreenInfo::default(); // 1920x1080
        // Top-right corner (1919, 10) should be ignored when dead-zone is 28px.
        assert_eq!(detect_edge_hit(&screen, 1919, 10, 28), None);
        // Middle of right edge (1919, 540) should trigger Right at ~0.5.
        let (edge, pos) = detect_edge_hit(&screen, 1919, 540, 28).unwrap();
        assert_eq!(edge, Edge::Right);
        assert!((pos - 0.5).abs() < 0.01);
    }
}
