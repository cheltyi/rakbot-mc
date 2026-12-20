//! общий граф проходимости: каждый бот своими перемещениями добавляет рёбра
//! между ячейками 8x8x8, маршруты между ячейками кэшируются и переиспользуются
use azalea::{BlockPos, Vec3};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

pub type Cell = (i32, i32, i32);
const CELL: i32 = 8;

pub fn cell_of(p: Vec3) -> Cell {
    (
        (p.x.floor() as i32).div_euclid(CELL),
        (p.y.floor() as i32).div_euclid(CELL),
        (p.z.floor() as i32).div_euclid(CELL),
    )
}

#[derive(Default)]
pub struct Nav {
    edges: HashMap<Cell, HashSet<Cell>>,
    /// точка, где реально стоял бот в этой ячейке
    spots: HashMap<Cell, BlockPos>,
    last: HashMap<String, Cell>,
    cache: HashMap<(Cell, Cell), Option<Vec<Cell>>>,
    pub hits: u64,
    pub misses: u64,
}

impl Nav {
    pub fn observe(&mut self, bot: &str, pos: Vec3) {
        let c = cell_of(pos);
        self.spots.entry(c).or_insert_with(|| {
            BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32)
        });
        if let Some(prev) = self.last.insert(bot.to_string(), c) {
            let adjacent = (prev.0 - c.0).abs() <= 1 && (prev.1 - c.1).abs() <= 1 && (prev.2 - c.2).abs() <= 1;
            if prev != c && adjacent {
                let fresh = self.edges.entry(prev).or_default().insert(c);
                self.edges.entry(c).or_default().insert(prev);
                if fresh {
                    // новое ребро может сделать проваленные поиски успешными
                    self.cache.retain(|_, v| v.is_some());
                }
            }
        }
    }

    /// бот застрял в ячейке: выкидываем её из графа и из кэша
    pub fn forget(&mut self, pos: Vec3) {
        let c = cell_of(pos);
        if let Some(ns) = self.edges.remove(&c) {
            for n in ns {
                if let Some(set) = self.edges.get_mut(&n) {
                    set.remove(&c);
                }
            }
        }
        self.spots.remove(&c);
        self.cache.retain(|_, v| v.as_ref().is_none_or(|p| !p.contains(&c)));
    }

    fn nearest_known(&self, c: Cell) -> Option<Cell> {
        if self.edges.contains_key(&c) {
            return Some(c);
        }
        let mut best: Option<(i32, Cell)> = None;
        for dx in -2..=2 {
            for dy in -2..=2 {
                for dz in -2..=2 {
                    let n = (c.0 + dx, c.1 + dy, c.2 + dz);
                    if self.edges.contains_key(&n) {
                        let d = dx.abs() + dy.abs() + dz.abs();
                        if best.is_none_or(|b| d < b.0) {
                            best = Some((d, n));
                        }
                    }
                }
            }
        }
        best.map(|b| b.1)
    }

    /// маршрут из точек, по которым уже ходили боты; None если графа нет
    pub fn route(&mut self, from: Vec3, to: Vec3) -> Option<Vec<BlockPos>> {
        let s = self.nearest_known(cell_of(from))?;
        let g = self.nearest_known(cell_of(to))?;
        if s == g {
            return None;
        }
        let path = match self.cache.get(&(s, g)) {
            Some(p) => {
                self.hits += 1;
                p.clone()
            }
            None => {
                self.misses += 1;
                let p = self.astar(s, g);
                self.cache.insert((s, g), p.clone());
                if let Some(p) = &p {
                    let mut rev = p.clone();
                    rev.reverse();
                    self.cache.insert((g, s), Some(rev));
                }
                p
            }
        }?;
        let mut pts: Vec<BlockPos> = path
            .iter()
            .skip(1)
            .step_by(3)
            .filter_map(|c| self.spots.get(c).copied())
            .collect();
        if let Some(last) = path.last().and_then(|c| self.spots.get(c)) {
            if pts.last() != Some(last) {
                pts.push(*last);
            }
        }
        Some(pts)
    }

    fn astar(&self, s: Cell, g: Cell) -> Option<Vec<Cell>> {
        let h = |c: Cell| ((c.0 - g.0).abs() + (c.1 - g.1).abs() + (c.2 - g.2).abs()) as u32;
        let mut open = BinaryHeap::new();
        open.push(Reverse((h(s), 0u32, s)));
        let mut came: HashMap<Cell, Cell> = HashMap::new();
        let mut best: HashMap<Cell, u32> = HashMap::from([(s, 0)]);
        let mut expanded = 0;
        while let Some(Reverse((_, cost, c))) = open.pop() {
            if c == g {
                let mut path = vec![c];
                let mut cur = c;
                while let Some(&p) = came.get(&cur) {
                    path.push(p);
                    cur = p;
                }
                path.reverse();
                return Some(path);
            }
            expanded += 1;
            if expanded > 50_000 {
                return None;
            }
            if cost > *best.get(&c).unwrap_or(&u32::MAX) {
                continue;
            }
            for &n in self.edges.get(&c).into_iter().flatten() {
                let nc = cost + 1;
                if nc < *best.get(&n).unwrap_or(&u32::MAX) {
                    best.insert(n, nc);
                    came.insert(n, c);
                    open.push(Reverse((nc + h(n), nc, n)));
                }
            }
        }
        None
    }
}
