//! How the work area is divided into slots for icons.

use std::collections::HashSet;

pub type Slot = (i32, i32);

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Grid {
    pub width: i32,
    pub height: i32,
    pub cell: (i32, i32),
    columns: i32,
    rows: i32,
}

impl Grid {
    pub fn new(width: i32, height: i32, cell: (i32, i32)) -> Self {
        Self { width, height, cell, columns: (width / cell.0).max(1), rows: (height / cell.1).max(1) }
    }

    pub fn position(&self, slot: Slot) -> (i32, i32) {
        (slot.0 * self.width / self.columns, slot.1 * self.height / self.rows)
    }

    /// A slot's position as fractions of the work area, as positions are saved.
    pub fn fractions(&self, slot: Slot) -> (f64, f64) {
        let (x, y) = self.position(slot);
        (x as f64 / self.width as f64, y as f64 / self.height as f64)
    }

    /// The free slot closest to a position.
    pub fn nearest_free(&self, x: f64, y: f64, taken: &HashSet<Slot>) -> Slot {
        self.slots()
            .filter(|slot| !taken.contains(slot))
            .min_by_key(|slot| {
                let (sx, sy) = self.position(*slot);
                ((sx as f64 - x).powi(2) + (sy as f64 - y).powi(2)) as i64
            })
            .unwrap_or((self.columns - 1, self.rows - 1))
    }

    /// The first free slot, going down each column from the top left.
    pub fn first_free(&self, taken: &HashSet<Slot>) -> Slot {
        self.slots().find(|slot| !taken.contains(slot)).unwrap_or((self.columns - 1, self.rows - 1))
    }

    fn slots(&self) -> impl Iterator<Item = Slot> + use<> {
        let rows = self.rows;
        (0..self.columns).flat_map(move |column| (0..rows).map(move |row| (column, row)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CELL: (i32, i32) = (120, 106);

    #[test]
    fn matches_positions_saved_by_ding() {
        // Three icons on a 1920x1048 work area, saved by Gtk4 Desktop Icons NG.
        let grid = Grid::new(1920, 1048, CELL);
        let mut taken = HashSet::new();
        for (fraction, row) in [(0.6679389312977099, 6), (0.7795801526717557, 7), (0.8902671755725191, 8)] {
            let slot = grid.nearest_free(0.934375 * 1920.0, fraction * 1048.0, &taken);
            assert_eq!(slot, (15, row));
            taken.insert(slot);
        }
    }

    #[test]
    fn slots_fill_downwards_and_never_collide() {
        let grid = Grid::new(240, 212, CELL);
        let mut taken = HashSet::new();
        for expected in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            let slot = grid.first_free(&taken);
            assert_eq!(slot, expected);
            taken.insert(slot);
        }
        // A full desktop still gives an answer.
        assert_eq!(grid.first_free(&taken), (1, 1));
        assert_eq!(grid.nearest_free(0.0, 0.0, &taken), (1, 1));
    }

    #[test]
    fn positions_round_trip() {
        let grid = Grid::new(1920, 1046, CELL);
        for slot in grid.slots() {
            let (x, y) = grid.fractions(slot);
            assert_eq!(grid.nearest_free(x * 1920.0, y * 1046.0, &HashSet::new()), slot);
        }
    }
}
