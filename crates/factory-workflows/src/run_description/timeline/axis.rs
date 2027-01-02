//! One wall-clock axis shared by all rows. The union of measured spans
//! is the only place to look for a common break.
use super::Row;

const LONG_GAP_MS: u64 = 15 * 60_000;
const BREAK_WIDTH: f64 = 18.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub from: i64,
    pub to: i64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Axis {
    pub first: i64,
    pub last: i64,
    pub gaps: Vec<Gap>,
    measured: u64,
}

impl Axis {
    pub(super) fn from_rows(
        rows: &[Row],
        started: Option<i64>,
        through: Option<i64>,
        compress: bool,
    ) -> Option<Self> {
        let mut spans = rows
            .iter()
            .flat_map(|r| r.bars.iter())
            .map(|b| (b.start, b.end))
            .collect::<Vec<_>>();
        spans.sort_unstable();
        let first = spans.first()?.0;
        let first = started.filter(|&t| t <= first).unwrap_or(first);
        let mut cursor = first;
        let mut gaps = vec![];
        let mut skipped = 0;
        if let Some(end) = through {
            spans.push((end, end));
        }
        for (a, b) in spans {
            if compress && a > cursor && a.abs_diff(cursor) > LONG_GAP_MS {
                gaps.push(Gap {
                    from: cursor,
                    to: a,
                });
                skipped += a.abs_diff(cursor);
            }
            cursor = cursor.max(b);
        }
        Some(Self {
            first,
            last: cursor,
            gaps,
            measured: cursor.abs_diff(first) - skipped,
        })
    }
    /// The comparison rows cover elapsed time, including holds.
    /// A common break must be idle on those rows as well.
    pub fn compare_since(&mut self, from: i64) {
        self.gaps.retain_mut(|gap| {
            gap.to = gap.to.min(from);
            gap.to > gap.from && gap.to.abs_diff(gap.from) > LONG_GAP_MS
        });
        self.measured = self.last.abs_diff(self.first)
            - self.gaps.iter().map(|g| g.to.abs_diff(g.from)).sum::<u64>();
    }

    pub fn position(&self, time: i64, width: f32) -> f32 {
        let time = time.clamp(self.first, self.last);
        let count = self.gaps.len() as f64;
        let width = f64::from(width);
        let unit = if count == 0. {
            0.
        } else if self.measured == 0 {
            width / count
        } else {
            BREAK_WIDTH.min(width * 0.4 / count)
        };
        let mut elapsed = time.abs_diff(self.first);
        let mut before = 0.;
        for gap in &self.gaps {
            if gap.from >= time {
                break;
            }
            let covered = time.min(gap.to).abs_diff(gap.from);
            elapsed -= covered;
            before += unit * covered as f64 / gap.to.abs_diff(gap.from) as f64;
        }
        let track = width - unit * count;
        (before + track * (elapsed as f64 / self.measured.max(1) as f64)) as f32
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub left: f32,
    pub width: f32,
    pub line: usize,
    pub minimum: bool,
    pub start: f32,
    pub end: f32,
}
impl Row {
    /// Reserve enough room for the label and keyboard target. The
    /// marker inside each minimum-width target still uses true time.
    pub fn place(&self, axis: &Axis, width: f32, min: f32) -> Vec<Placement> {
        let mut ends = Vec::<f32>::new();
        self.bars
            .iter()
            .map(|b| {
                let start = axis.position(b.start, width);
                let end = axis.position(b.end, width);
                let actual = (end - start).max(0.);
                let w = actual.max(min).min(width);
                let left = start.min(width - w);
                let line = ends.iter().position(|&x| x <= left).unwrap_or(ends.len());
                if line == ends.len() {
                    ends.push(0.)
                }
                ends[line] = left + w;
                Placement {
                    left,
                    width: w,
                    line,
                    minimum: w > actual,
                    start,
                    end,
                }
            })
            .collect()
    }
}
