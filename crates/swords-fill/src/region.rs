//! Regions: the room map of a grid. It splits the grid into regions that meet at only a few
//! answers, says how much room each region has, ranks them toughest first and checks, region by
//! region, whether each one can be filled.
//!
//! Terms (the same as the regional mode design):
//!
//! - **Answer graph**: one node per answer (letters are ignored, so regions stay put while the
//!   grid fills; only black squares and walls change them), an edge where two answers share a
//!   square. A **part** is a connected piece of it.
//! - **Joint**: a small set of answers whose removal splits a piece into pieces of at least
//!   [`M`] squares (squares on joint answers do not count). A **loose joint** has at most
//!   [`K_LOOSE`] answers. A **firm joint** has at most [`K_FIRM`] answers; it is used only for a
//!   piece with no loose joint that is still over [`CAP`] squares.
//! - **Border answer**: an answer in a joint (or in a leftover piece under `M` squares, which
//!   joins the border).
//! - **Region**: a piece left when every joint is removed: its inner answers and their squares.
//! - **Seam square**: a square where only border answers pass. It belongs to no region.
//!
//! How joints are found: minimum vertex cuts (max-flow, one unit per answer) between small seed
//! balls around pairs of answers far apart in the graph (radius 0, 1 and 2), stopping above
//! `K_FIRM`. Loose joints first: the fewest answers, then the largest second piece. If none,
//! and the piece is over `CAP` squares, the firm joint with the best ratio (answers in the cut /
//! squares in the second piece, which must be at least [`MIN_FIRM_PIECE`]). Then the same on each
//! piece. This is the measuring prototype of the design (`regions-measure/split2.py`) in Rust:
//! the same answer order, pairs and seeds, so the same regions.
//!
//! Room per region is `flex::estimate_groups` on its empty squares. The fill check ([`prove`])
//! runs the letter search (`letters.rs`) on each region alone, with its inner answers to fill and
//! its border answers kept fillable but never filled, on the loosest word list autofill may use.
//! Any fill of the grid gives each region such a fill, so "no fill" for a region proves the grid
//! has none and names the region. If every region fills alone, a short whole-grid search gives
//! the verdict, because regions can fill alone and still fail together.
//!
//! No `std::time::Instant` here (WebAssembly): time comes from the `instant` crate.

use crate::engine::{self, FillStatus, Options};
use crate::flex::{self, Flex};
use crate::letters::{self, Outcome, Role, Search};
use crate::puzzle::{Dir, Puzzle, SlotInfo};
use anyhow::Result;
use ingrid_core::types::WordId;
use instant::Instant;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

/// The most answers in a loose joint.
pub const K_LOOSE: usize = 3;
/// The most answers in a firm joint.
pub const K_FIRM: usize = 6;
/// The fewest squares a piece needs to be a region (one 3x3 block).
pub const M: usize = 9;
/// A piece with no loose joint is split with a firm joint only when it has more squares than this
/// (about a quarter of a 15x15's squares).
pub const CAP: usize = 60;
/// The fewest squares of the second piece of a firm joint.
pub const MIN_FIRM_PIECE: usize = 20;
/// Pairs of seed answers tried per piece, about.
const PAIRS: usize = 400;
/// Time for the region checks before the whole-grid search, at most.
pub const PROOF_TIME: Duration = Duration::from_millis(1500);
/// The weakest word-list score the fill check allows (as autofill's `relax_to`).
pub const RELAX_TO: u16 = 40;
/// Fill by region names a region to start with only when its room is under this. Under it a region
/// needs care (autofill gives such grids the letter search; room 1.2 fills about half the time);
/// above it any order works, so nothing is named.
pub const START_BELOW: f64 = 1.45;
/// The fewest clear regions for Fill by region to be offered.
pub const MIN_CLEAR: usize = 2;

// ---------------------------------------------------------------- the split (no word list)

/// One answer in the split.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Answer {
    /// Slot key: "x,y,across" or "x,y,down".
    pub key: String,
    /// Short label: "14A", "6D".
    pub label: String,
    /// Its letters, `_` for an empty square.
    pub pattern: String,
}

impl Answer {
    fn of(s: &SlotInfo) -> Answer {
        Answer { key: s.key.clone(), label: crate::edit::label(s), pattern: s.pattern.replace('.', "_") }
    }

    /// "14-Across _A_Q_".
    pub fn long(&self) -> String {
        format!("{} {}", long_label(&self.label), self.pattern)
    }
}

/// "14A" gives "14-Across".
pub fn long_label(label: &str) -> String {
    let (n, d) = label.split_at(label.len().saturating_sub(1));
    format!("{n}-{}", if d == "A" { "Across" } else { "Down" })
}

/// How an answer came to be on a border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Joint {
    Loose,
    Firm,
}

/// The grid split into regions. Black squares and walls only.
#[derive(Debug, Clone)]
pub struct Split {
    pub width: usize,
    pub height: usize,
    /// Parts (separate sub-problems).
    pub parts: usize,
    /// Regions, numbered in reading order by their first square.
    pub regions: Vec<SplitRegion>,
    /// The region of each square: `at[y][x]`. None for black squares and seam squares.
    pub at: Vec<Vec<Option<usize>>>,
    /// Every answer and its squares: across answers row by row, then down answers column by column.
    pub answers: Vec<(Answer, Vec<(usize, usize)>)>,
    /// The joint that put each answer on a border (None: an inner answer).
    pub joint: Vec<Option<Joint>>,
    /// Joints used: (loose, firm).
    pub joints: (usize, usize),
}

/// One region of a split: its part (from 0), its inner answers (indexes into `Split::answers`)
/// and its squares (x, y), row by row.
#[derive(Debug, Clone)]
pub struct SplitRegion {
    pub part: usize,
    pub inner: Vec<usize>,
    pub squares: Vec<(usize, usize)>,
}

impl Split {
    /// Regions that this answer's squares are in.
    pub fn regions_of(&self, answer: usize) -> Vec<usize> {
        let mut r: Vec<usize> = self.answers[answer].1.iter().filter_map(|&(x, y)| self.at[y][x]).collect();
        r.sort();
        r.dedup();
        r
    }
}

/// A region's name: its number, from 1.
pub fn name(i: usize) -> String {
    (i + 1).to_string()
}

/// Where a set of squares sits in the grid, in words: "top left", "middle", "bottom", ...
pub fn place(squares: &[(usize, usize)], width: usize, height: usize) -> String {
    if squares.is_empty() {
        return String::new();
    }
    let n = squares.len() as f64;
    let cx = squares.iter().map(|s| s.0 as f64 + 0.5).sum::<f64>() / n / width.max(1) as f64;
    let cy = squares.iter().map(|s| s.1 as f64 + 0.5).sum::<f64>() / n / height.max(1) as f64;
    let third = |v: f64| if v < 1.0 / 3.0 { 0 } else if v < 2.0 / 3.0 { 1 } else { 2 };
    let v = ["top", "", "bottom"][third(cy)];
    let h = ["left", "", "right"][third(cx)];
    match (v, h) {
        ("", "") => "middle".into(),
        ("", h) => h.into(),
        (v, "") => v.into(),
        (v, h) => format!("{v} {h}"),
    }
}

/// The answer graph.
struct Graph {
    adj: Vec<Vec<usize>>,
    /// Squares of each answer, as y * width + x.
    cells: Vec<Vec<usize>>,
    n_cells: usize,
}

/// A joint found in a piece: its answers, the second-largest big piece, the pieces left, their
/// sizes and the squares on border answers so far.
struct Candidate {
    cut: Vec<usize>,
    second: usize,
    pieces: Vec<Vec<usize>>,
    sizes: Vec<usize>,
    border: Vec<bool>,
}

/// The flow network of one piece for its vertex cuts. Node i of the piece (local index): in =
/// 2i, out = 2i + 1; then the source and the sink. Built once per piece; each cut only changes the
/// seed capacities.
struct Flow {
    head: Vec<usize>,
    next: Vec<usize>,
    to: Vec<usize>,
    base: Vec<u32>,
    cap: Vec<u32>,
    /// Per local node: its in-to-out edge, its source-to-in edge and its out-to-sink edge.
    inner: Vec<usize>,
    from_src: Vec<usize>,
    to_snk: Vec<usize>,
    /// Breadth-first search state.
    seen: Vec<bool>,
    via: Vec<usize>,
    queue: VecDeque<usize>,
}

const INF: u32 = u32::MAX / 2;
const NIL: usize = usize::MAX;

impl Flow {
    fn add(&mut self, u: usize, v: usize, c: u32) -> usize {
        for (a, b, c) in [(u, v, c), (v, u, 0)] {
            self.to.push(b);
            self.base.push(c);
            self.next.push(self.head[a]);
            self.head[a] = self.to.len() - 1;
        }
        self.to.len() - 2
    }

    /// The network of a piece; `local[a]` is answer a's index in the piece.
    fn new(g: &Graph, piece: &[usize], local: &[usize]) -> Flow {
        let n = piece.len();
        let mut f = Flow {
            head: vec![NIL; 2 * n + 2],
            next: vec![],
            to: vec![],
            base: vec![],
            cap: vec![],
            inner: vec![0; n],
            from_src: vec![0; n],
            to_snk: vec![0; n],
            seen: vec![false; 2 * n + 2],
            via: vec![NIL; 2 * n + 2],
            queue: VecDeque::new(),
        };
        let (src, snk) = (2 * n, 2 * n + 1);
        for (i, &v) in piece.iter().enumerate() {
            f.inner[i] = f.add(2 * i, 2 * i + 1, 1);
            for &u in &g.adj[v] {
                if local[u] != NIL {
                    f.add(2 * i + 1, 2 * local[u], INF);
                }
            }
            f.from_src[i] = f.add(src, 2 * i, 0);
            f.to_snk[i] = f.add(2 * i + 1, snk, 0);
        }
        f.cap = f.base.clone();
        f
    }

    /// The minimum vertex cut between the seed sets (local indexes; seeds are never cut): the
    /// nodes whose in-node the source still reaches in the final residual graph but whose out-node
    /// it does not. That is the cut closest to the source, the same whatever paths the flow took.
    /// None when it has more than `limit` nodes. Empty when nothing joins the seeds.
    fn min_cut(&mut self, s: &[usize], t: &[usize], limit: usize) -> Option<Vec<usize>> {
        let n = self.inner.len();
        let (src, snk) = (2 * n, 2 * n + 1);
        self.cap.copy_from_slice(&self.base);
        for &v in s {
            self.cap[self.inner[v]] = INF;
            self.cap[self.from_src[v]] = INF;
        }
        for &v in t {
            self.cap[self.inner[v]] = INF;
            self.cap[self.to_snk[v]] = INF;
        }
        let mut flow = 0;
        loop {
            self.seen.iter_mut().for_each(|x| *x = false);
            self.seen[src] = true;
            self.queue.clear();
            self.queue.push_back(src);
            'bfs: while let Some(u) = self.queue.pop_front() {
                let mut e = self.head[u];
                while e != NIL {
                    let v = self.to[e];
                    if !self.seen[v] && self.cap[e] > 0 {
                        self.seen[v] = true;
                        self.via[v] = e;
                        if v == snk {
                            break 'bfs;
                        }
                        self.queue.push_back(v);
                    }
                    e = self.next[e];
                }
            }
            if !self.seen[snk] {
                break;
            }
            let mut v = snk;
            while v != src {
                let e = self.via[v];
                self.cap[e] -= 1;
                self.cap[e ^ 1] += 1;
                v = self.to[e ^ 1];
            }
            flow += 1;
            if flow > limit {
                return None;
            }
        }
        // The last search did not reach the sink, so it ran to the end: `seen` is the full reach.
        Some((0..n).filter(|&i| self.seen[2 * i] && !self.seen[2 * i + 1]).collect())
    }
}

/// Scratch space for counting squares without allocating.
struct Scratch {
    stamp: Vec<u32>,
    mark: u32,
}

impl Graph {
    /// Connected groups of the alive answers among `nodes`, ordered by their lowest answer; each
    /// sorted. `nodes` must be sorted.
    fn components(&self, nodes: &[usize], alive: &[bool]) -> Vec<Vec<usize>> {
        let mut seen = vec![false; self.adj.len()];
        let mut out = vec![];
        for &s in nodes {
            if !alive[s] || seen[s] {
                continue;
            }
            let mut comp = vec![s];
            seen[s] = true;
            let mut i = 0;
            while i < comp.len() {
                let a = comp[i];
                i += 1;
                for &b in &self.adj[a] {
                    if alive[b] && !seen[b] {
                        seen[b] = true;
                        comp.push(b);
                    }
                }
            }
            comp.sort();
            out.push(comp);
        }
        out
    }

    /// Squares of these answers that are not on the border.
    fn size(&self, answers: &[usize], border: &[bool], sc: &mut Scratch) -> usize {
        sc.mark += 1;
        let mut n = 0;
        for &a in answers {
            for &c in &self.cells[a] {
                if sc.stamp[c] != sc.mark {
                    sc.stamp[c] = sc.mark;
                    if !border[c] {
                        n += 1;
                    }
                }
            }
        }
        n
    }

    /// Breadth-first distances from `a` inside the piece (usize::MAX: not reached).
    fn distances(&self, a: usize, alive: &[bool], d: &mut [usize]) {
        d.iter_mut().for_each(|v| *v = usize::MAX);
        d[a] = 0;
        let mut q = VecDeque::from([a]);
        while let Some(u) = q.pop_front() {
            for &v in &self.adj[u] {
                if alive[v] && d[v] == usize::MAX {
                    d[v] = d[u] + 1;
                    q.push_back(v);
                }
            }
        }
    }

    /// The answer and its neighbours up to `r` steps away, inside the piece.
    fn ball(&self, a: usize, r: usize, alive: &[bool]) -> Vec<bool> {
        let mut inb = vec![false; self.adj.len()];
        inb[a] = true;
        let mut frontier = vec![a];
        for _ in 0..r {
            let mut next = vec![];
            for &u in &frontier {
                for &v in &self.adj[u] {
                    if alive[v] && !inb[v] {
                        inb[v] = true;
                        next.push(v);
                    }
                }
            }
            frontier = next;
        }
        inb
    }

    /// Joints of one piece: min cuts between seed balls of answer pairs at least 3 apart, kept
    /// when at least two pieces have `M` or more squares.
    fn candidates(&self, piece: &[usize], border: &[bool], sc: &mut Scratch) -> Vec<Candidate> {
        let mut alive = vec![false; self.adj.len()];
        for &a in piece {
            alive[a] = true;
        }
        let mut pairs: Vec<(usize, usize, usize)> = vec![];
        let mut d = vec![usize::MAX; self.adj.len()];
        for &a in piece {
            self.distances(a, &alive, &mut d);
            for &b in piece {
                if b > a && d[b] != usize::MAX && d[b] >= 3 {
                    pairs.push((d[b], a, b));
                }
            }
        }
        pairs.sort_by(|x, y| y.cmp(x));
        let step = (pairs.len() / PAIRS).max(1);
        let mut local = vec![NIL; self.adj.len()];
        for (i, &a) in piece.iter().enumerate() {
            local[a] = i;
        }
        let mut flow = Flow::new(self, piece, &local);
        let members = |inb: &[bool]| -> Vec<usize> { piece.iter().filter(|&&v| inb[v]).map(|&v| local[v]).collect() };
        let mut seen: HashSet<Vec<usize>> = HashSet::new();
        let mut out = vec![];
        for &(_, a, b) in pairs.iter().step_by(step) {
            for r in 0..3 {
                let (sb, tb) = (self.ball(a, r, &alive), self.ball(b, r, &alive));
                if piece.iter().any(|&v| sb[v] && tb[v]) {
                    break;
                }
                let Some(cut) = flow.min_cut(&members(&sb), &members(&tb), K_FIRM) else { continue };
                let cut: Vec<usize> = cut.into_iter().map(|i| piece[i]).collect();
                if cut.is_empty() || !seen.insert(cut.clone()) {
                    continue;
                }
                let mut border2 = border.to_vec();
                for &c in &cut {
                    for &q in &self.cells[c] {
                        border2[q] = true;
                    }
                    alive[c] = false;
                }
                let pieces = self.components(piece, &alive);
                for &c in &cut {
                    alive[c] = true;
                }
                let sizes: Vec<usize> = pieces.iter().map(|p| self.size(p, &border2, sc)).collect();
                let mut big: Vec<usize> = sizes.iter().copied().filter(|&s| s >= M).collect();
                if big.len() < 2 {
                    continue;
                }
                big.sort();
                out.push(Candidate { second: big[big.len() - 2], cut, pieces, sizes, border: border2 });
            }
        }
        out
    }

    /// Split one piece: a loose joint if there is one, else a firm joint for a big piece, then the
    /// same on each piece of `M` squares or more. Returns the regions (answer sets).
    fn split(&self, piece: Vec<usize>, border: &[bool], joint: &mut [Option<Joint>], joints: &mut (usize, usize), sc: &mut Scratch) -> Vec<Vec<usize>> {
        let size = self.size(&piece, border, sc);
        let cands = self.candidates(&piece, border, sc);
        let mut pick: Option<(&Candidate, Joint)> = None;
        for c in cands.iter().filter(|c| c.cut.len() <= K_LOOSE) {
            // Fewest answers, then the largest second piece; the first wins a tie.
            let key = |c: &Candidate| (c.cut.len(), std::cmp::Reverse(c.second));
            if pick.is_none_or(|(b, _)| key(c) < key(b)) {
                pick = Some((c, Joint::Loose));
            }
        }
        if pick.is_none() && size > CAP {
            for c in cands.iter().filter(|c| c.second >= MIN_FIRM_PIECE) {
                // Lowest answers / second piece; the first wins a tie.
                if pick.is_none_or(|(b, _)| c.cut.len() * b.second < b.cut.len() * c.second) {
                    pick = Some((c, Joint::Firm));
                }
            }
        }
        let Some((c, kind)) = pick else { return vec![piece] };
        match kind {
            Joint::Loose => joints.0 += 1,
            Joint::Firm => joints.1 += 1,
        }
        for &a in &c.cut {
            joint[a] = Some(kind);
        }
        let mut out = vec![];
        for (p, &s) in c.pieces.iter().zip(&c.sizes) {
            if s >= M {
                out.extend(self.split(p.clone(), &c.border, joint, joints, sc));
            } else {
                // A leftover under M squares joins the border.
                for &a in p {
                    joint[a] = Some(kind);
                }
            }
        }
        out
    }
}

/// Split the grid into parts and regions. Black squares and walls only (letters are ignored),
/// and the same answer on every run.
pub fn split(p: &Puzzle) -> Split {
    let (width, height) = (p.width(), p.height());
    // Across answers row by row, then down answers column by column (the prototype's order, which
    // settles ties).
    let mut slots: Vec<SlotInfo> = p.slots();
    slots.sort_by_key(|s| match s.dir {
        Dir::Across => (0, s.y, s.x),
        Dir::Down => (1, s.x, s.y),
    });
    let answers: Vec<(Answer, Vec<(usize, usize)>)> = slots.iter().map(|s| (Answer::of(s), s.cells())).collect();
    let cells: Vec<Vec<usize>> = answers.iter().map(|(_, sq)| sq.iter().map(|&(x, y)| y * width + x).collect()).collect();
    let n_cells = width * height;
    let mut through: Vec<Vec<usize>> = vec![vec![]; n_cells];
    for (a, sq) in cells.iter().enumerate() {
        for &c in sq {
            through[c].push(a);
        }
    }
    let mut adj: Vec<Vec<usize>> = vec![vec![]; answers.len()];
    for t in &through {
        if let [a, b] = t[..] {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    for a in adj.iter_mut() {
        a.sort();
        a.dedup();
    }
    let g = Graph { adj, cells, n_cells };
    let all: Vec<usize> = (0..answers.len()).collect();
    let parts = g.components(&all, &vec![true; answers.len()]);
    let mut sc = Scratch { stamp: vec![0; g.n_cells], mark: 0 };
    let mut joint: Vec<Option<Joint>> = vec![None; answers.len()];
    let mut joints = (0, 0);
    let border = vec![false; g.n_cells];
    let mut pieces: Vec<(usize, Vec<usize>)> = vec![];
    for (i, part) in parts.iter().enumerate() {
        let regions = g.split(part.clone(), &border, &mut joint, &mut joints, &mut sc);
        pieces.extend(regions.into_iter().map(|r| (i, r)));
    }
    // A square belongs to the region of the inner answers through it; seams (only border answers)
    // belong to none.
    let mut owner: Vec<Option<usize>> = vec![None; n_cells];
    let mut inner = vec![false; answers.len()];
    for (r, (_, members)) in pieces.iter().enumerate() {
        for &a in members {
            inner[a] = true;
            for &c in &g.cells[a] {
                owner[c] = Some(r);
            }
        }
    }
    for (a, j) in joint.iter_mut().enumerate() {
        if inner[a] {
            *j = None;
        } else if j.is_none() {
            *j = Some(Joint::Loose);
        }
    }
    let mut squares: Vec<Vec<(usize, usize)>> = vec![vec![]; pieces.len()];
    for (c, o) in owner.iter().enumerate() {
        if let Some(r) = o {
            squares[*r].push((c % width, c / width));
        }
    }
    // Number regions in reading order by their first square.
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by_key(|&r| squares[r].first().map(|s| (s.1, s.0)));
    let mut new_id = vec![0; pieces.len()];
    for (i, &r) in order.iter().enumerate() {
        new_id[r] = i;
    }
    let regions: Vec<SplitRegion> = order.iter().map(|&r| SplitRegion { part: pieces[r].0, inner: pieces[r].1.clone(), squares: squares[r].clone() }).collect();
    let mut at = vec![vec![None; width]; height];
    for (c, o) in owner.iter().enumerate() {
        if let Some(r) = o {
            at[c / width][c % width] = Some(new_id[*r]);
        }
    }
    Split { width, height, parts: parts.len(), regions, at, answers, joint, joints }
}

/// The split drawn as text: region squares by number (1-9, then a-z), `+` for seams, `#` black.
pub fn draw(sp: &Split) -> Vec<String> {
    let sym = |r: usize| char::from_digit((r + 1) as u32, 36).unwrap_or('*');
    let mut white = vec![vec![false; sp.width]; sp.height];
    for (_, sq) in &sp.answers {
        for &(x, y) in sq {
            white[y][x] = true;
        }
    }
    (0..sp.height)
        .map(|y| {
            (0..sp.width)
                .map(|x| match sp.at[y][x] {
                    Some(r) => sym(r),
                    None if white[y][x] => '+',
                    None => '#',
                })
                .collect()
        })
        .collect()
}

// ---------------------------------------------------------------- the report

/// The fill check's answer for one region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Not checked (`regions` without the check).
    NotChecked,
    /// Every square has a letter.
    Filled,
    /// It has a fill on its own (border answers kept fillable).
    Fills,
    /// Proved: it has no fill, even if every square outside it is free. The grid has none.
    NoFill,
    /// No answer in the time.
    Unknown,
}

impl Status {
    pub fn word(self) -> &'static str {
        match self {
            Status::NotChecked => "not checked",
            Status::Filled => "filled",
            Status::Fills => "fills",
            Status::NoFill => "no fill",
            Status::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Region {
    /// Its number (1, 2, ...), in reading order by its first square. Stays put while the grid fills.
    pub name: String,
    /// "top left", "middle", ...
    pub place: String,
    /// The part it is in (from 1).
    pub part: usize,
    /// Its squares, (x, y), row by row: the squares of its inner answers.
    pub squares: Vec<(usize, usize)>,
    /// Its squares with no letter yet.
    pub empty: usize,
    /// Its inner answers.
    pub inner: Vec<Answer>,
    /// Border answers that touch it.
    pub border: Vec<Answer>,
    /// A clear region: every border answer that touches it comes from a loose joint, so it meets
    /// the rest of the grid at only a few answers. A region cut out by a firm joint is not clear:
    /// the cut is there only to keep a big open area small. Fill by region works on clear regions.
    pub clear: bool,
    /// Estimated fills per empty square (`flex.rs`); 0 when an answer through it has no word.
    /// None when it has no empty square.
    pub room: Option<f64>,
    /// Natural log of its estimated fills (null when there are none).
    #[serde(serialize_with = "finite_or_null")]
    pub log_fills: Option<f64>,
    /// Room under `flex::ROOMY`.
    pub tough: bool,
    /// dead, very tough, tough, medium, roomy or filled.
    pub difficulty: &'static str,
    /// 1 = the toughest region: the order of work.
    pub rank: usize,
    pub status: Status,
    /// Why it has no fill, or why the check could not tell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The answers that block it (when it has no fill).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocking: Vec<Answer>,
}

fn finite_or_null<S: serde::Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v.filter(|v| v.is_finite()) {
        Some(v) => s.serialize_some(&v),
        None => s.serialize_none(),
    }
}

/// A border answer and the regions it touches.
#[derive(Debug, Clone, Serialize)]
pub struct Border {
    #[serde(flatten)]
    pub answer: Answer,
    /// Names of the regions its squares are in.
    pub regions: Vec<String>,
    /// From a firm joint (the regions on its sides are tied more tightly).
    pub firm: bool,
}

/// The whole grid's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fillable {
    NotChecked,
    /// A full fill was found.
    Yes,
    /// Every region fills on its own; no full fill found yet.
    Probably,
    /// Proved: no fill.
    No,
    /// No fill found and no proof in the time.
    Unknown,
    /// No empty square.
    Full,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    pub fillable: Fillable,
    /// A few words for a status line: "Fillable", "Not fillable · region 1", ...
    pub headline: String,
    /// One or two plain sentences.
    pub message: String,
    /// The regions that block a fill (names).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<String>,
    /// The weakest word-list score the check allowed.
    pub min_score: u16,
    pub seconds: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub width: usize,
    pub height: usize,
    pub parts: usize,
    /// In number order. `rank` gives the toughest-first order.
    pub regions: Vec<Region>,
    pub borders: Vec<Border>,
    /// Squares where only border answers pass (no region), row by row.
    pub seams: Vec<(usize, usize)>,
    /// Joints used.
    pub loose_joints: usize,
    pub firm_joints: usize,
    /// The whole grid's room.
    pub room: Option<f64>,
    /// Regions with room under this are tough (`flex::ROOMY`).
    pub tough_below: f64,
    /// The grid has at least [`MIN_CLEAR`] clear regions: Fill by region is worth offering. From
    /// black squares and walls only, so letters never change it.
    pub by_region: bool,
    /// The clear region to fill first (its name): the toughest one with empty squares, when its
    /// room is under [`START_BELOW`]. None when no clear region is that tight, or when the grid has
    /// no fill (fix that first).
    pub start: Option<String>,
    pub verdict: Verdict,
}

impl Report {
    /// Work out [`Report::start`] from the regions as they are now (room, letters, the check).
    fn set_start(&mut self) {
        let dead = self.verdict.fillable == Fillable::No || self.regions.iter().any(|g| g.status == Status::NoFill || g.room.is_some_and(|v| v <= 0.0));
        self.start = if dead || !self.by_region {
            None
        } else {
            self.regions.iter().filter(|g| g.clear && g.empty > 0).min_by_key(|g| g.rank).filter(|g| g.room.is_some_and(|v| v < START_BELOW)).map(|g| g.name.clone())
        };
    }

    /// Regions toughest first.
    pub fn by_rank(&self) -> Vec<&Region> {
        let mut v: Vec<&Region> = self.regions.iter().collect();
        v.sort_by_key(|r| r.rank);
        v
    }
}

/// dead, very tough, tough, medium or roomy (filled when there is no empty square).
pub fn difficulty(room: Option<f64>) -> &'static str {
    match room {
        None => "filled",
        Some(v) if v <= 0.0 => "dead",
        Some(v) if v < flex::TIGHT => "very tough",
        Some(v) if v < flex::ROOMY => "tough",
        Some(v) if v < 1.5 => "medium",
        Some(_) => "roomy",
    }
}

/// Word lists per config slot after the crossing check (unpruned when it fails).
fn pruned(p: &Puzzle, o: &Options, cfg: &engine::Cfg) -> (engine::CheckReport, Vec<Vec<WordId>>) {
    let (check, elim) = engine::check_with(p, o, cfg);
    let lists = (0..cfg.slot_configs.len())
        .map(|i| if check.consistent { cfg.slot_options[i].iter().copied().filter(|&w| !elim[i].contains(w)).collect() } else { cfg.slot_options[i].clone() })
        .collect();
    (check, lists)
}

/// The room map: the split, each region's room, rank and border. No search (fast enough for
/// every edit). The verdict is `NotChecked` (or `Full`); [`prove`] fills it in.
pub fn map(p: &Puzzle, o: &Options) -> Result<Report> {
    let sp = split(p);
    let n = sp.regions.len();
    let any_empty = p.grid.iter().any(|r| r.contains('.'));
    let (rooms, whole) = if n == 0 || !any_empty {
        (vec![None; n], None)
    } else {
        let cfg = engine::build_config(p, o)?;
        let (check, lists) = pruned(p, o, &cfg);
        let at = &sp.at;
        let mut rooms = flex::estimate_groups(&cfg, &lists, &p.grid, &|x, y| at.get(y).and_then(|r| r.get(x)).copied().flatten(), n);
        let mut whole = flex::estimate(&cfg, &lists, &p.grid);
        if !check.consistent {
            whole = whole.map(|f| Flex { value: 0.0, log_fills: f64::NEG_INFINITY, ..f });
            // The crossing check found a dead end: the regions holding its hottest squares are dead.
            if let Some(h) = &check.hotspots {
                let top = h.cells.first().map_or(0.0, |c| c.heat);
                for c in h.cells.iter().filter(|c| c.heat >= top * 0.5) {
                    if let Some(r) = sp.at[c.y][c.x]
                        && let Some(f) = rooms[r].as_mut()
                    {
                        *f = Flex { value: 0.0, log_fills: f64::NEG_INFINITY, ..*f };
                    }
                }
            }
        }
        (rooms, whole.map(|f| f.value))
    };
    Ok(report_from(p, &sp, &rooms, whole))
}

fn report_from(p: &Puzzle, sp: &Split, rooms: &[Option<Flex>], whole: Option<f64>) -> Report {
    let n = sp.regions.len();
    let mut border: Vec<Vec<Answer>> = vec![vec![]; n];
    let mut clear = vec![true; n];
    let mut borders = vec![];
    for (a, (ans, _)) in sp.answers.iter().enumerate() {
        let Some(kind) = sp.joint[a] else { continue };
        let rs = sp.regions_of(a);
        for &r in &rs {
            border[r].push(ans.clone());
        }
        if kind == Joint::Firm {
            for &r in &rs {
                clear[r] = false;
            }
        }
        borders.push(Border { answer: ans.clone(), regions: rs.iter().map(|&r| name(r)).collect(), firm: kind == Joint::Firm });
    }
    // Border answers by clue number, across first.
    let order_key = |a: &Answer| {
        let (n, d) = a.label.split_at(a.label.len().saturating_sub(1));
        (n.parse::<usize>().unwrap_or(0), d.to_string())
    };
    for b in border.iter_mut() {
        b.sort_by_key(order_key);
    }
    let mut regions: Vec<Region> = sp
        .regions
        .iter()
        .enumerate()
        .map(|(i, reg)| {
            let f = rooms.get(i).copied().flatten();
            let room = f.map(|f| f.value);
            Region {
                name: name(i),
                place: place(&reg.squares, sp.width, sp.height),
                part: reg.part + 1,
                squares: reg.squares.clone(),
                empty: reg.squares.iter().filter(|&&(x, y)| p.cell(x, y) == '.').count(),
                inner: reg.inner.iter().map(|&a| sp.answers[a].0.clone()).collect(),
                border: std::mem::take(&mut border[i]),
                clear: clear[i],
                room,
                log_fills: f.map(|f| f.log_fills),
                tough: room.is_some_and(|v| v < flex::ROOMY),
                difficulty: difficulty(room),
                rank: 0,
                status: if f.is_none() { Status::Filled } else { Status::NotChecked },
                why: None,
                blocking: vec![],
            }
        })
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        let ra = regions[a].room.unwrap_or(f64::INFINITY);
        let rb = regions[b].room.unwrap_or(f64::INFINITY);
        ra.total_cmp(&rb).then(regions[b].squares.len().cmp(&regions[a].squares.len())).then(a.cmp(&b))
    });
    for (rank, &r) in order.iter().enumerate() {
        regions[r].rank = rank + 1;
    }
    let full = !p.grid.iter().any(|r| r.contains('.'));
    let verdict = if full || n == 0 {
        Verdict { fillable: Fillable::Full, headline: "Full".into(), message: "The grid has no empty squares.".into(), regions: vec![], min_score: 0, seconds: 0.0 }
    } else {
        Verdict { fillable: Fillable::NotChecked, headline: "Not checked".into(), message: "Not checked.".into(), regions: vec![], min_score: 0, seconds: 0.0 }
    };
    let mut seams: Vec<(usize, usize)> = sp.answers.iter().flat_map(|(_, sq)| sq.iter().copied()).filter(|&(x, y)| sp.at[y][x].is_none()).collect();
    seams.sort_by_key(|&(x, y)| (y, x));
    seams.dedup();
    let by_region = regions.iter().filter(|g| g.clear).count() >= MIN_CLEAR;
    let mut report = Report {
        width: sp.width,
        height: sp.height,
        parts: sp.parts,
        regions,
        borders,
        seams,
        loose_joints: sp.joints.0,
        firm_joints: sp.joints.1,
        room: whole,
        tough_below: flex::ROOMY,
        by_region,
        start: None,
        verdict,
    };
    report.set_start();
    report
}

// ---------------------------------------------------------------- the fill check

/// The two answers of the crossing where a search failed most, from its dead-end counts per
/// crossing (`letters::Search::wipeouts`), among crossings in `inside` (None: any).
pub(crate) fn worst_crossing(cfg: &engine::Cfg, wipeouts: &[f32], inside: Option<&dyn Fn(usize, usize) -> bool>) -> Option<(usize, usize)> {
    let mut best: Option<(f32, usize, usize)> = None;
    for s in &cfg.slot_configs {
        let coords = s.cell_coords();
        for (i, c) in s.crossings.iter().enumerate() {
            let Some(c) = c else { continue };
            if c.other_slot_id < s.id {
                continue;
            }
            let v = wipeouts.get(c.crossing_id).copied().unwrap_or(0.0);
            if v <= 0.0 || inside.is_some_and(|f| !f(coords[i].0, coords[i].1)) {
                continue;
            }
            if best.is_none_or(|(b, _, _)| v > b) {
                best = Some((v, s.id, c.other_slot_id));
            }
        }
    }
    best.map(|(_, a, b)| (a, b))
}

/// "region 1", "regions 1 and 3", "regions 1, 2 and 3".
fn region_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("region {a}"),
        [a @ .., b] => format!("regions {} and {b}", a.join(", ")),
    }
}

/// Check, region by region, whether the grid can be filled, and fill in each region's status and
/// the verdict. `seconds` is the whole budget: the region checks take up to half (at most
/// `PROOF_TIME`), toughest region first; a whole-grid search takes the rest. Words down to
/// `relax_to` (or the options' own `min_score`, if lower) count, with no quality floor: the
/// loosest list autofill may use, so "no fill" here means autofill cannot fill it either.
pub fn prove(p: &Puzzle, o: &Options, report: &mut Report, seconds: Duration, relax_to: u16) -> Result<()> {
    let r = prove_regions(p, o, report, seconds, relax_to);
    // The check may have found a region with no fill: then there is no region to start with.
    report.set_start();
    r
}

fn prove_regions(p: &Puzzle, o: &Options, report: &mut Report, seconds: Duration, relax_to: u16) -> Result<()> {
    let start = Instant::now();
    let loose = Options { min_score: relax_to.min(o.min_score), quality_floor: None, relaxed: None, ..o.clone() };
    let score = loose.min_score;
    report.verdict.min_score = score;
    if report.verdict.fillable == Fillable::Full {
        return Ok(());
    }
    let answers: HashMap<String, Answer> = report.regions.iter().flat_map(|r| r.inner.iter().chain(&r.border)).map(|a| (a.key.clone(), a.clone())).chain(report.borders.iter().map(|b| (b.answer.key.clone(), b.answer.clone()))).collect();
    let region_at: HashMap<(usize, usize), usize> = report.regions.iter().enumerate().flat_map(|(i, r)| r.squares.iter().map(move |&s| (s, i))).collect();
    let cfg = engine::build_config(p, &loose)?;
    let keys: Vec<String> = (0..cfg.slot_configs.len()).map(|i| engine::slot_key(&cfg, i)).collect();
    let answer_of = |slot: usize| -> Answer { answers.get(&keys[slot]).cloned().unwrap_or_else(|| Answer { key: keys[slot].clone(), label: keys[slot].clone(), pattern: String::new() }) };
    let regions_of_key = |key: &str| -> Vec<usize> { report.regions.iter().enumerate().filter(|(_, r)| r.inner.iter().chain(&r.border).any(|a| a.key == key)).map(|(i, _)| i).collect() };
    let done = |report: &mut Report, fillable: Fillable, blocking: Vec<usize>, message: String| {
        let names: Vec<String> = blocking.iter().map(|&r| report.regions[r].name.clone()).collect();
        let headline = match fillable {
            Fillable::Yes => "Fillable".to_string(),
            Fillable::Probably => "Probably fillable".to_string(),
            Fillable::No if names.is_empty() => "Not fillable".to_string(),
            Fillable::No => format!("Not fillable · {}", region_list(&names)),
            Fillable::Unknown => "Unknown".to_string(),
            Fillable::NotChecked => "Not checked".to_string(),
            Fillable::Full => "Full".to_string(),
        };
        report.verdict = Verdict { fillable, headline, message, regions: names, min_score: score, seconds: start.elapsed().as_secs_f32() };
    };

    // 1. The crossing check on the loose list.
    let (check, _) = engine::check_with(p, &loose, &cfg);
    if let Some(dead) = check.slots.iter().find(|s| !s.complete && s.pattern_matches == 0) {
        let a = answers.get(&dead.key).cloned().unwrap_or_else(|| Answer { key: dead.key.clone(), label: dead.label.clone(), pattern: dead.pattern.replace('.', "_") });
        let why = format!("{} has no word that fits (words scoring {score} or more).", a.long());
        let hit = regions_of_key(&a.key);
        for &r in &hit {
            let reg = &mut report.regions[r];
            reg.status = Status::NoFill;
            reg.why = Some(why.clone());
            reg.blocking = vec![a.clone()];
        }
        done(report, Fillable::No, hit, format!("No fill: {why}"));
        return Ok(());
    }
    if !check.consistent {
        let hot: Vec<Answer> = check.hotspots.as_ref().map(|h| h.slots.iter().take(2).filter_map(|s| answers.get(&s.key).cloned()).collect()).unwrap_or_default();
        let names = hot.iter().map(Answer::long).collect::<Vec<_>>().join(" and ");
        let why = if names.is_empty() { "The crossing check finds a dead end: some answer has no word that fits its crossings.".to_string() } else { format!("The crossing check finds a dead end at {names}: no words fit there together.") };
        let mut hit: Vec<usize> = hot.iter().flat_map(|a| regions_of_key(&a.key)).collect();
        hit.sort();
        hit.dedup();
        for &r in &hit {
            let reg = &mut report.regions[r];
            reg.status = Status::NoFill;
            reg.why = Some(why.clone());
            reg.blocking = hot.clone();
        }
        done(report, Fillable::No, hit, format!("No fill. {why}"));
        return Ok(());
    }

    // 2. Each region alone, toughest first.
    let region_budget = PROOF_TIME.min(seconds / 2);
    let slot_of: HashMap<&str, usize> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let mut order: Vec<usize> = (0..report.regions.len()).filter(|&r| report.regions[r].status != Status::Filled).collect();
    order.sort_by_key(|&r| report.regions[r].rank);
    // One region and no border: its check is the whole-grid search, so it gets the whole budget.
    let single = report.regions.len() == 1 && report.borders.is_empty();
    for (k, &r) in order.iter().enumerate() {
        let left = region_budget.saturating_sub(start.elapsed());
        let per = left / (order.len() - k) as u32;
        let reg = &report.regions[r];
        let mut roles = vec![Role::Wild; keys.len()];
        for a in &reg.border {
            if let Some(&s) = slot_of.get(a.key.as_str()) {
                roles[s] = Role::Check;
            }
        }
        for a in &reg.inner {
            if let Some(&s) = slot_of.get(a.key.as_str()) {
                roles[s] = Role::Fill;
            }
        }
        let time = if single { seconds.saturating_sub(start.elapsed()) } else { per };
        let Some(mut s) = Search::with_roles(&cfg, &loose, 0, roles, &HashMap::new()) else {
            anyhow::bail!("this word list has more than 64 letters");
        };
        let out = s.run(Some(Instant::now() + time), None);
        let reg = &mut report.regions[r];
        match out {
            Outcome::Filled(_) => reg.status = Status::Fills,
            Outcome::Stopped => {
                reg.status = Status::Unknown;
                reg.why = Some(format!("The check ran out of time ({:.1} s) before it found a fill or proved there is none.", time.as_secs_f32()));
            }
            Outcome::NoFill => {
                reg.status = Status::NoFill;
                let mine = |x: usize, y: usize| region_at.get(&(x, y)) == Some(&r);
                let worst = worst_crossing(&cfg, &s.wipeouts, Some(&mine)).or_else(|| worst_crossing(&cfg, &s.wipeouts, None));
                let why = match worst {
                    Some((a, b)) => {
                        let (a, b) = (answer_of(a), answer_of(b));
                        let w = format!("It has no fill, even with every square outside it free. The search fails most often where {} crosses {}.", a.long(), b.long());
                        reg.blocking = vec![a, b];
                        w
                    }
                    None => "It has no fill, even with every square outside it free.".to_string(),
                };
                reg.why = Some(why);
            }
        }
    }
    if let Some(&r) = order.iter().find(|&&r| report.regions[r].status == Status::NoFill) {
        let reg = &report.regions[r];
        let msg = if single { "No fill.".to_string() } else { format!("No fill: region {} ({}) has no fill, even with every other square free.", reg.name, reg.place) };
        done(report, Fillable::No, vec![r], msg);
        return Ok(());
    }
    if single {
        let (f, msg) = match report.regions[0].status {
            Status::Fills => (Fillable::Yes, format!("A fill exists with words scoring {score} or more.")),
            _ => (Fillable::Unknown, format!("No fill found in {:.1} s, and no proof that there is none.", start.elapsed().as_secs_f32())),
        };
        done(report, f, vec![], msg);
        return Ok(());
    }

    // 3. Every region fills alone (or is unknown): the whole grid, with the time left.
    drop(cfg);
    let tight = report.regions.iter().filter_map(|r| r.room).fold(f64::INFINITY, f64::min) < 1.45;
    let half = seconds.saturating_sub(start.elapsed()).max(Duration::from_millis(300)) / 2;
    let mut last: Option<engine::FillReport> = None;
    for i in 0..2 {
        let t = if i == 0 { half } else { seconds.saturating_sub(start.elapsed()).max(Duration::from_millis(150)) };
        let r = if (i == 0) == tight { letters::fill(p, &loose, t, 0, None)? } else { engine::fill_search(p, &loose, t, 0, None, true)? };
        let stop = !matches!(r.status, FillStatus::Timeout);
        last = Some(r);
        if stop {
            break;
        }
    }
    let last = last.expect("the loop runs at least once");
    let all_pass = report.regions.iter().all(|r| matches!(r.status, Status::Fills | Status::Filled));
    match last.status {
        FillStatus::Filled => {
            for reg in report.regions.iter_mut().filter(|r| r.status == Status::Unknown) {
                reg.status = Status::Fills;
                reg.why = None;
            }
            done(report, Fillable::Yes, vec![], format!("A fill exists with words scoring {score} or more."));
        }
        FillStatus::Impossible => {
            // Name the border answer where the search failed most, and the regions it touches.
            let hot = last.hotspots.as_ref().and_then(|h| h.slots.iter().find_map(|s| report.borders.iter().find(|b| b.answer.key == s.key)).cloned());
            let (blocking, msg) = match hot {
                Some(b) => {
                    let idx: Vec<usize> = b.regions.iter().filter_map(|n| report.regions.iter().position(|r| &r.name == n)).collect();
                    (idx, format!("No fill: each region fills on its own, but not all together. The search fails most often at {}, between {}.", b.answer.long(), region_list(&b.regions)))
                }
                None => (vec![], "No fill: each region fills on its own, but not all together.".to_string()),
            };
            done(report, Fillable::No, blocking, msg);
        }
        _ if all_pass => {
            done(report, Fillable::Probably, vec![], format!("Every region fills on its own, but no full fill was found in {:.1} s.", start.elapsed().as_secs_f32()));
        }
        _ => {
            let unknown = report.regions.iter().filter(|r| r.status == Status::Unknown).map(|r| r.name.clone()).collect::<Vec<_>>();
            done(report, Fillable::Unknown, vec![], format!("No fill found in {:.1} s, and no proof that there is none (not settled: {}).", start.elapsed().as_secs_f32(), region_list(&unknown)));
        }
    }
    Ok(())
}

/// The room map and, with `check`, the fill check: [`map`] then [`prove`].
pub fn regions(p: &Puzzle, o: &Options, check: Option<Duration>, relax_to: u16) -> Result<Report> {
    let mut r = map(p, o)?;
    if let Some(t) = check {
        prove(p, o, &mut r, t, relax_to)?;
    }
    Ok(r)
}

// ---------------------------------------------------------------- text

fn room_text(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{v:.2}"))
}

/// A rounded count from its natural log: "40", "1,200", "10^8".
pub fn about(log: f64) -> String {
    if log > (1e6f64).ln() {
        return format!("10^{:.0}", log / std::f64::consts::LN_10);
    }
    let n = log.exp();
    let n = if n < 100.0 {
        n.round()
    } else {
        let p = 10f64.powi(n.log10().floor() as i32 - 1);
        (n / p).round() * p
    };
    let digits = format!("{}", n.max(0.0) as u64);
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The report as text for the command line: the verdict, then one line per region, toughest
/// first. `why` adds the reasons for regions with trouble. `cmd` is the command to suggest for the
/// reasons (e.g. "puz regions my-puzzle.json").
pub fn render(r: &Report, why: bool, cmd: &str) -> String {
    if r.verdict.fillable == Fillable::Full {
        return format!("{}\n", r.verdict.message);
    }
    let mut s = String::new();
    if r.verdict.fillable == Fillable::NotChecked {
        s += "Fillable: not checked.\n";
    } else {
        s += &format!("{}. {}\n", r.verdict.headline, r.verdict.message);
    }
    let parts = if r.parts == 1 { String::new() } else { format!(" in {} separate parts", r.parts) };
    if r.regions.len() == 1 {
        s += "One region: the grid does not split.\n";
    } else {
        s += &format!("{} regions{parts}, toughest first (room under {:.2} is tough):\n", r.regions.len(), r.tough_below);
    }
    s += "\n";
    let place_w = r.regions.iter().map(|g| g.place.len()).max().unwrap_or(5).max(5);
    s += &format!("  {:>6}  {:<place_w$}  {:>7}  {:>5}  {:<10}  {:>12}  {:<11}  {}\n", "Region", "Where", "Squares", "Room", "Difficulty", "Fills", "Status", "Border");
    for g in r.by_rank() {
        let fills = g.log_fills.filter(|v| v.is_finite()).map(|v| format!("about {}", about(v))).unwrap_or_else(|| if g.room == Some(0.0) { "none".into() } else { "-".into() });
        let border = g.border.iter().map(|a| a.label.as_str()).collect::<Vec<_>>().join(", ");
        s += &format!("  {:>6}  {:<place_w$}  {:>7}  {:>5}  {:<10}  {:>12}  {:<11}  {}\n", g.name, g.place, g.squares.len(), room_text(g.room), g.difficulty, fills, g.status.word(), border);
    }
    s += "\n";
    let firm: Vec<&str> = r.borders.iter().filter(|b| b.firm).map(|b| b.answer.label.as_str()).collect();
    if !firm.is_empty() {
        s += &format!("Firm borders (they tie the regions on each side more tightly): {}.\n", firm.join(", "));
    }
    if !r.seams.is_empty() {
        s += &format!("Seam squares (only border answers pass; no region owns them): {}.\n", r.seams.len());
    }
    s += &format!("Whole grid: room {}.\n", room_text(r.room));
    if r.regions.len() > 1 {
        let unclear: Vec<&str> = r.regions.iter().filter(|g| !g.clear).map(|g| g.name.as_str()).collect();
        if !r.by_region {
            s += "Fill by region: not offered. The grid has no clear regions (regions that meet the rest at only a few answers).\n";
        } else if !unclear.is_empty() {
            let names: Vec<String> = unclear.iter().map(|n| n.to_string()).collect();
            s += &format!("Fill by region: offered, without {} (cut by a firm border, so not clear).\n", region_list(&names));
        }
    }
    if let Some(g) = r.start.as_ref().and_then(|n| r.regions.iter().find(|g| &g.name == n)) {
        s += &format!("Start with region {} ({}): the toughest, room {}.\n", g.name, g.place, room_text(g.room));
    }
    let trouble: Vec<&Region> = r.by_rank().into_iter().filter(|g| g.status == Status::NoFill || g.status == Status::Unknown || g.tough).collect();
    if why {
        if trouble.is_empty() {
            s += "\nNo trouble areas: no region is tough, and none failed the check.\n";
        } else {
            s += "\nTrouble areas:\n";
            for g in &trouble {
                let what = match g.status {
                    Status::NoFill => "no fill".to_string(),
                    Status::Unknown => "not settled".to_string(),
                    _ => format!("{} (room {})", g.difficulty, room_text(g.room)),
                };
                s += &format!("  Region {} ({}): {what}.", g.name, g.place);
                match &g.why {
                    Some(w) => s += &format!(" {w}\n"),
                    None => {
                        let est = g.log_fills.filter(|v| v.is_finite()).map(|v| format!(" About {} fills.", about(v))).unwrap_or_default();
                        s += &format!("{est}\n");
                    }
                }
            }
        }
    } else if !trouble.is_empty() && !cmd.is_empty() {
        s += &format!("Run `{cmd} --why` for the trouble areas.\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn puzzle(rows: &[&str]) -> Puzzle {
        let mut p = Puzzle::blank("t", rows[0].len(), rows.len(), "none");
        p.grid = rows.iter().map(|r| r.to_string()).collect();
        p
    }

    fn sizes(sp: &Split) -> Vec<usize> {
        let mut v: Vec<usize> = sp.regions.iter().map(|r| r.squares.len()).collect();
        v.sort_by(|a, b| b.cmp(a));
        v
    }

    const CORNERS: [&str; 11] = [
        "....###....", //
        "....###....",
        "....###....",
        "...........",
        "###.....###",
        "###.....###",
        "###.....###",
        "...........",
        "....###....",
        "....###....",
        "....###....",
    ];

    fn report_with_rooms(p: &Puzzle, rooms: &[f64]) -> Report {
        let sp = split(p);
        let rooms: Vec<Option<Flex>> = rooms.iter().map(|&v| Some(Flex { value: v, log_fills: 1.0, empty: 1 })).collect();
        assert_eq!(rooms.len(), sp.regions.len());
        report_from(p, &sp, &rooms, None)
    }

    /// Fill by region is offered for clear regions only: a grid that does not split has none.
    #[test]
    fn by_region_needs_clear_regions() {
        let r = report_with_rooms(&puzzle(&CORNERS), &[2.0, 2.0, 2.0, 2.0, 2.0]);
        assert!(r.by_region && r.regions.iter().all(|g| g.clear) && r.firm_joints == 0);
        // Roomy everywhere: no region to start with.
        assert_eq!(r.start, None);
        let cavern = puzzle(&["#######", "#.....#", "#.....#", "#.....#", "#.....#", "#.....#", "#######"]);
        let r = report_with_rooms(&cavern, &[1.0]);
        assert!(!r.by_region);
        assert_eq!(r.start, None);
    }

    /// The region to start with is the toughest open one, only when it is tight, and never in a
    /// grid with a dead region.
    #[test]
    fn start_is_the_toughest_tight_region() {
        let p = puzzle(&CORNERS);
        let r = report_with_rooms(&p, &[2.0, 1.3, 2.0, 1.1, 2.0]);
        assert_eq!(r.start.as_deref(), Some("4"));
        let r = report_with_rooms(&p, &[2.0, 1.5, 2.0, 1.46, 2.0]);
        assert_eq!(r.start, None);
        let r = report_with_rooms(&p, &[2.0, 0.0, 2.0, 1.1, 2.0]);
        assert_eq!(r.start, None);
        // A region with no empty square is passed over.
        let mut rows = CORNERS.map(String::from);
        let sp = split(&p);
        for &(x, y) in &sp.regions[3].squares {
            rows[y].replace_range(x..x + 1, "A");
        }
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let r = report_with_rooms(&puzzle(&rows), &[2.0, 1.3, 2.0, 1.1, 2.0]);
        assert_eq!(r.start.as_deref(), Some("2"));
    }

    /// One open area (a cavern): one region, no border.
    #[test]
    fn a_cavern_is_one_region() {
        let p = puzzle(&["#######", "#.....#", "#.....#", "#.....#", "#.....#", "#.....#", "#######"]);
        let sp = split(&p);
        assert_eq!(sp.parts, 1);
        assert_eq!(sp.regions.len(), 1);
        assert_eq!(sp.regions[0].squares.len(), 25);
        assert!(sp.joint.iter().all(|j| j.is_none()));
    }

    /// Four corners, each joined to the middle by short answers: each corner is its own region.
    #[test]
    fn four_corners_joined_by_short_cuts() {
        let p = puzzle(&CORNERS);
        let sp = split(&p);
        let pic = draw(&sp);
        assert_eq!(sp.parts, 1);
        let mut seen = HashSet::new();
        for (x, y) in [(0, 0), (10, 0), (0, 10), (10, 10)] {
            let r = sp.at[y][x].unwrap_or_else(|| panic!("{pic:#?}"));
            assert!(seen.insert(r), "{pic:#?}");
        }
        assert!(sp.regions.len() >= 4, "{pic:#?}");
        // Regions are numbered in reading order.
        assert_eq!(sp.at[0][0], Some(0), "{pic:#?}");
        // The same split every time, and letters do not change it.
        assert_eq!(draw(&split(&p)), pic);
        let mut q = p.clone();
        q.grid[0] = "CATS###DOGS".into();
        assert_eq!(draw(&split(&q)), pic);
    }

    /// A dense 15x15 with every area tied in well stays one region.
    #[test]
    fn a_dense_grid_does_not_split() {
        let sp = split(&puzzle(&SAMPLE[0].1));
        assert_eq!(sp.regions.len(), 1, "{:#?}", draw(&sp));
    }

    /// Two areas with no square in common are two parts.
    #[test]
    fn separate_areas_are_parts() {
        let p = puzzle(&["....#....", "....#....", "....#....", "....#...."]);
        let sp = split(&p);
        assert_eq!(sp.parts, 2);
        assert_eq!(sp.regions.len(), 2);
        assert_eq!(place(&sp.regions[0].squares, 9, 4), "left");
    }

    /// Benchmark grids (letters removed) and the prototype's split of each: (id, rows, region
    /// sizes largest first, loose joints, firm joints, border answers).
    #[allow(clippy::type_complexity)]
    const SAMPLE: &[(&str, [&str; 15], &str, usize, usize, usize)] = &[
        (
            "sweep-open-15x15-b22-p1",
            [
                ".........#.....",
                "...............",
                "...............",
                "#....#.....#...",
                "......#....#...",
                "...#....#.....#",
                "..........#...#",
                "...............",
                "#...#..........",
                "#.....#....#...",
                "...#....#......",
                "...#.....#....#",
                "...............",
                "...............",
                ".....#.........",
            ],
            "203",
            0,
            0,
            0,
        ),
        (
            "square-15x15-easy",
            [
                "...###.....#...",
                ".....#.....#...",
                ".....#.....#...",
                "###.....###....",
                "...##...#......",
                "...#...#....###",
                ".....##........",
                ".....#...#.....",
                "........##.....",
                "###....#...#...",
                "......#...##...",
                "....###.....###",
                "...#.....#.....",
                "...#.....#.....",
                "...#.....###...",
            ],
            "31/24/24/24/19/19/15/15",
            7,
            0,
            11,
        ),
        (
            "square-15x15-standard",
            [
                "#....#...#.....",
                "#........#.....",
                "...............",
                "......#...#...#",
                ".....###...#...",
                "#........#.....",
                "...#....##.....",
                "....#.....#....",
                ".....##....#...",
                ".....#........#",
                "...#...###.....",
                "#...#...#......",
                "...............",
                ".....#........#",
                ".....#...#....#",
            ],
            "73/73/21/21",
            3,
            0,
            8,
        ),
        (
            "sweep-open-15x15-b38-p4",
            [
                "##...#...#.....",
                "##.............",
                "...............",
                "...#......##...",
                ".......###.....",
                ".......##......",
                ".....#......###",
                "....#.....#....",
                "###......#.....",
                "......##.......",
                ".....###.......",
                "...##......#...",
                "...............",
                ".............##",
                ".....#...#...##",
            ],
            "80/54/49",
            0,
            2,
            8,
        ),
        (
            "sweep-seed-15x15-e0-p2",
            [
                "....###...#...#",
                "......#........",
                "...............",
                "...#.....#.....",
                "....#....##...#",
                "#...##....#....",
                "........#......",
                "...#.......#...",
                "......#........",
                "....#....##...#",
                "#...##....#....",
                ".....#.....#...",
                "...............",
                "........#......",
                "#...#...###....",
            ],
            "58/58/30/30",
            1,
            2,
            14,
        ),
        (
            "sweep-long-15x15-l1-p3",
            [
                "...#...#...#...",
                "...#.......#...",
                "...#...........",
                "#...#....##...#",
                "###......#.....",
                ".......##......",
                ".....#.........",
                "...............",
                ".........#.....",
                "......##.......",
                ".....#......###",
                "#...##....#...#",
                "...........#...",
                "...#.......#...",
                "...#...#...#...",
            ],
            "39/39/35/35/12/12",
            4,
            1,
            12,
        ),
        (
            "example-open-15-needs-blocks",
            [
                "....#.....#....",
                "....#.....#....",
                "...............",
                "...#....#......",
                "###.....#...###",
                "......#........",
                "...............",
                "...#.#...#.#...",
                "...............",
                "........#......",
                "###...#.....###",
                "......#....#...",
                "...............",
                "....#.....#....",
                "....#.....#....",
            ],
            "47/26/26/17/17/15/15",
            6,
            0,
            15,
        ),
        (
            "sweep-open-15x15-b42-p3",
            [
                "#...##...#....#",
                "#....#...#....#",
                "..............#",
                "......#...##...",
                "....#.....#....",
                ".....#...#.....",
                "...#...#......#",
                "...#...#...#...",
                "#......#...#...",
                ".....#...#.....",
                "....#.....#....",
                "...##...#......",
                "#..............",
                "#....#...#....#",
                "#....#...##...#",
            ],
            "30/28/25/24/22",
            3,
            1,
            27,
        ),
    ];

    /// The same regions as the measuring prototype (`regions-measure/regions.csv` of the design),
    /// on a sample of the benchmark grid set.
    #[test]
    fn matches_the_prototype() {
        for (id, rows, want, loose, firm, cut) in SAMPLE {
            let sp = split(&puzzle(rows));
            let got = sizes(&sp).iter().map(|s| s.to_string()).collect::<Vec<_>>().join("/");
            let border = sp.joint.iter().filter(|j| j.is_some()).count();
            assert_eq!((got.as_str(), sp.joints.0, sp.joints.1, border), (*want, *loose, *firm, *cut), "{id}\n{:#?}", draw(&sp));
        }
    }

    /// Fast enough for every edit in the builder.
    #[test]
    fn splits_in_milliseconds() {
        let t = Instant::now();
        for (_, rows, ..) in SAMPLE {
            split(&puzzle(rows));
        }
        let each = t.elapsed() / SAMPLE.len().max(1) as u32;
        // Generous, to catch a slow search, not a busy machine (a 15x15 takes about 30 ms of CPU
        // in a release build; debug builds are many times slower).
        assert!(each < Duration::from_millis(if cfg!(debug_assertions) { 10_000 } else { 1000 }), "{each:?} per 15x15");
    }

    #[test]
    fn names_and_counts() {
        assert_eq!(name(0), "1");
        assert_eq!(about((40f64).ln()), "40");
        assert_eq!(about((1234f64).ln()), "1,200");
        assert_eq!(long_label("14A"), "14-Across");
        assert_eq!(region_list(&["1".into(), "2".into()]), "regions 1 and 2");
    }

    #[test]
    fn one_group_is_the_whole_estimate() {
        crate::need_list!();
        let p = puzzle(&CORNERS);
        let o = Options { min_score: 50, ..Default::default() };
        let cfg = engine::build_config(&p, &o).unwrap();
        let (_, lists) = pruned(&p, &o, &cfg);
        let one = flex::estimate_groups(&cfg, &lists, &p.grid, &|_, _| Some(0), 1)[0].unwrap();
        let whole = flex::estimate(&cfg, &lists, &p.grid).unwrap();
        assert!((one.log_fills - whole.log_fills).abs() < 1e-6 && one.empty == whole.empty, "{one:?} {whole:?}");
        drop(cfg);
        let r = map(&p, &o).unwrap();
        let mut ranks: Vec<usize> = r.regions.iter().map(|g| g.rank).collect();
        ranks.sort();
        assert_eq!(ranks, (1..=r.regions.len()).collect::<Vec<_>>());
        assert!(r.regions.iter().all(|g| g.room.is_some_and(|v| v > 0.0)));
    }

    /// A corner whose answers cannot be filled: the check names its region, not the others.
    #[test]
    fn an_unfillable_corner_is_named() {
        crate::need_list!();
        let mut rows = CORNERS.map(String::from);
        rows[1] = "QXZJ###....".into();
        rows[2] = "XQJZ###....".into();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let p = puzzle(&rows);
        let o = Options { min_score: 50, ..Default::default() };
        let r = regions(&p, &o, Some(Duration::from_secs(4)), RELAX_TO).unwrap();
        let text = render(&r, true, "");
        assert_eq!(r.verdict.fillable, Fillable::No, "{text}");
        let bad: Vec<&Region> = r.regions.iter().filter(|g| g.status == Status::NoFill).collect();
        assert!(!bad.is_empty(), "{text}");
        assert!(bad.iter().all(|g| g.squares.iter().any(|&(x, y)| x < 5 && y < 4)), "{text}");
        assert!(bad[0].why.is_some());
        assert!(r.verdict.headline.starts_with("Not fillable"), "{text}");
    }

    #[test]
    fn an_open_grid_is_fillable() {
        crate::need_list!();
        let p = puzzle(&CORNERS);
        let o = Options { min_score: 50, ..Default::default() };
        let r = regions(&p, &o, Some(Duration::from_secs(5)), RELAX_TO).unwrap();
        let text = render(&r, true, "puz regions my-puzzle.json");
        assert!(matches!(r.verdict.fillable, Fillable::Yes | Fillable::Probably), "{text}");
        assert!(r.regions.iter().all(|g| g.status == Status::Fills), "{text}");
        assert!(text.contains("toughest first"), "{text}");
    }

    /// The whole prototype table, not run by default: `REGION_GRIDS=path/to/grids.json
    /// REGION_CSV=path/to/regions.csv cargo test --release -p swords-fill region_prototype --
    /// --ignored --nocapture`. Prints each grid as `id,regions,loose,firm,border answers,sizes,ms`
    /// and fails on any grid that differs from the CSV.
    #[test]
    #[ignore]
    fn region_prototype() {
        let Some(path) = std::env::var_os("REGION_GRIDS") else { return };
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let want: HashMap<String, String> = std::env::var_os("REGION_CSV")
            .map(|p| std::fs::read_to_string(p).unwrap())
            .unwrap_or_default()
            .lines()
            .skip(1)
            .map(|l| {
                let f: Vec<&str> = l.split(',').collect();
                (f[0].to_string(), format!("{},{},{},{},{}", f[9], f[10], f[11], f[12], f[13]))
            })
            .collect();
        let mut bad = vec![];
        for g in v["grids"].as_array().unwrap() {
            let id = g["id"].as_str().unwrap();
            let rows: Vec<String> = g["grid"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().chars().map(|c| if c == '#' { '#' } else { '.' }).collect()).collect();
            let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
            let p = puzzle(&rows);
            let t = Instant::now();
            let sp = split(&p);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let border = sp.joint.iter().filter(|j| j.is_some()).count();
            let sz = sizes(&sp).iter().map(|s| s.to_string()).collect::<Vec<_>>().join("/");
            let got = format!("{},{},{},{},{}", sp.regions.len(), sp.joints.0, sp.joints.1, border, sz);
            let ok = want.get(id).is_none_or(|w| *w == got);
            println!("{id},{got},{ms:.1}{}", if ok { "" } else { "  DIFFERS from the prototype" });
            if !ok {
                bad.push(format!("{id}: got {got}, prototype {}", want[id]));
            }
            if std::env::var_os("REGION_SHOW").is_some() {
                for row in draw(&sp) {
                    println!("    {row}");
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
}
