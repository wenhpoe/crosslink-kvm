use crate::config::GridPos;
use crosslink_protocol::{Edge, ScreenInfo};
use std::collections::HashMap;

pub const HOST_NODE_ID: &str = "__host__";
pub const GRID_MIN_X: i32 = -2;
pub const GRID_MAX_X: i32 = 2;
pub const GRID_MIN_Y: i32 = -1;
pub const GRID_MAX_Y: i32 = 1;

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

fn in_bounds(pos: GridPos) -> bool {
    pos.x >= GRID_MIN_X && pos.x <= GRID_MAX_X && pos.y >= GRID_MIN_Y && pos.y <= GRID_MAX_Y
}

impl TopologyMap {
    pub fn new(host_screen: ScreenInfo) -> Self {
        Self::new_with_host_pos(host_screen, GridPos { x: 0, y: 0 })
    }

    pub fn new_with_host_pos(host_screen: ScreenInfo, host_pos: GridPos) -> Self {
        let pos = if in_bounds(host_pos) {
            host_pos
        } else {
            GridPos { x: 0, y: 0 }
        };
        let mut map = Self::default();
        map.nodes.insert(
            HOST_NODE_ID.to_string(),
            TopologyNode {
                device_id: HOST_NODE_ID.to_string(),
                pos,
                screen: host_screen,
            },
        );
        map
    }

    pub fn host_pos(&self) -> GridPos {
        self.nodes
            .get(HOST_NODE_ID)
            .map(|n| n.pos)
            .unwrap_or(GridPos { x: 0, y: 0 })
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
            Some(p) if in_bounds(p) && !self.is_occupied_by_other(&device_id, p) => p,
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

    /// Move ANY device (including `HOST_NODE_ID`) to `target` within the 5x3 grid.
    /// If another device occupies `target`, their positions are swapped cleanly.
    pub fn set_device_position(&mut self, device_id: &str, target: GridPos) -> Option<GridPos> {
        if !in_bounds(target) {
            return None;
        }
        let current_pos = self.nodes.get(device_id)?.pos;
        if current_pos == target {
            return Some(target);
        }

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

    pub fn set_client_position(&mut self, device_id: &str, target: GridPos) -> Option<GridPos> {
        self.set_device_position(device_id, target)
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
            .map(|(k, v)| (k.clone(), v.pos))
            .collect()
    }

    fn is_occupied_by_other(&self, device_id: &str, pos: GridPos) -> bool {
        self.nodes
            .values()
            .any(|n| n.device_id != device_id && n.pos == pos)
    }

    fn find_open_slot(&self, device_id: &str) -> GridPos {
        let hp = self.host_pos();
        let relative = [
            (1, 0),
            (-1, 0),
            (0, -1),
            (0, 1),
            (2, 0),
            (-2, 0),
            (1, -1),
            (-1, -1),
            (1, 1),
            (-1, 1),
        ];
        for (dx, dy) in relative {
            let c = GridPos {
                x: hp.x + dx,
                y: hp.y + dy,
            };
            if in_bounds(c) && !self.is_occupied_by_other(device_id, c) {
                return c;
            }
        }
        for y in GRID_MIN_Y..=GRID_MAX_Y {
            for x in GRID_MIN_X..=GRID_MAX_X {
                let c = GridPos { x, y };
                if !self.is_occupied_by_other(device_id, c) {
                    return c;
                }
            }
        }
        GridPos { x: 1, y: 0 }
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
    // Allow 2px boundary tolerance so macOS scaled Retina displays (whose floating-point
    // CGEventGetLocation may clamp 0.5-1.5px shy of virtual_width - 1) always trigger reliably.
    const EDGE_TOLERANCE: i32 = 2;
    let min_x = screen.virtual_x;
    let min_y = screen.virtual_y;
    let max_x = screen.virtual_x + (screen.virtual_width - 1).max(1);
    let max_y = screen.virtual_y + (screen.virtual_height - 1).max(1);
    let dz = corner_dead_zone_px.max(0);

    let in_vertical_span = y >= min_y + dz && y <= max_y - dz;
    let in_horizontal_span = x >= min_x + dz && x <= max_x - dz;

    if x <= min_x + EDGE_TOLERANCE && in_vertical_span {
        let norm = ((y - min_y) as f32 / (screen.virtual_height.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Left, norm));
    }
    if x >= max_x - EDGE_TOLERANCE && in_vertical_span {
        let norm = ((y - min_y) as f32 / (screen.virtual_height.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Right, norm));
    }
    if y <= min_y + EDGE_TOLERANCE && in_horizontal_span {
        let norm = ((x - min_x) as f32 / (screen.virtual_width.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Top, norm));
    }
    if y >= max_y - EDGE_TOLERANCE && in_horizontal_span {
        let norm = ((x - min_x) as f32 / (screen.virtual_width.max(1) as f32)).clamp(0.0, 1.0);
        return Some((Edge::Bottom, norm));
    }
    None
}

/// Compute safe re-entry cursor coordinates slightly inset from `edge` so returning
/// to Host doesn't immediately re-trigger the same edge.
pub fn reentry_coords(screen: &ScreenInfo, edge: Edge, normalized_pos: f32) -> (i32, i32) {
    let inset = 20;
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
    fn topology_neighbors_and_swapping_including_host() {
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
        topo.set_device_position("mac", GridPos { x: -1, y: 0 });
        assert_eq!(
            topo.neighbor_of(HOST_NODE_ID, Edge::Left).unwrap().device_id,
            "mac"
        );
        assert_eq!(
            topo.neighbor_of(HOST_NODE_ID, Edge::Right).unwrap().device_id,
            "linux"
        );

        // Move Host onto mac's slot (-1, 0): Host and mac swap cleanly!
        topo.set_device_position(HOST_NODE_ID, GridPos { x: -1, y: 0 });
        assert_eq!(topo.host_pos(), GridPos { x: -1, y: 0 });
        assert_eq!(
            topo.neighbor_of(HOST_NODE_ID, Edge::Right).unwrap().device_id,
            "mac"
        );
        assert_eq!(
            topo.neighbor_of("mac", Edge::Right).unwrap().device_id,
            "linux"
        );
    }

    #[test]
    fn corner_dead_zone_prevents_accidental_close_button_switch() {
        let screen = ScreenInfo::default();
        assert_eq!(detect_edge_hit(&screen, 1919, 10, 28), None);
        let (edge, pos) = detect_edge_hit(&screen, 1919, 540, 28).unwrap();
        assert_eq!(edge, Edge::Right);
        assert!((pos - 0.5).abs() < 0.01);
        // 1px Retina clamping tolerance still hits right edge cleanly
        let (edge2, _) = detect_edge_hit(&screen, 1918, 540, 28).unwrap();
        assert_eq!(edge2, Edge::Right);
        // Re-entry inset (12px) never falsely triggers edge hit
        assert_eq!(detect_edge_hit(&screen, 1907, 540, 28), None);
    }
}
