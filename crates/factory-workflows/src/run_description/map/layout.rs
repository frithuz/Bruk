use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub width: f32,
    /// Height of one body line, including leading.
    pub line: f32,
    /// Width of the widest ordinary reading character at this size.
    pub em: f32,
}
impl Metrics {
    pub fn new(width: f32) -> Self {
        Self {
            width,
            line: 19.,
            em: 15.,
        }
    }
    pub fn diameter(self) -> f32 {
        (self.line * 2.4).max(46.)
    }
    fn column(self) -> f32 {
        (self.em * 11.).max(self.diameter() + 48.)
    }
    fn pitch(self) -> f32 {
        self.diameter() + self.line * 4. + 22.
    }
}
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rect {
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn right(self) -> f32 {
        self.x + self.w
    }
    pub fn center(self) -> Point {
        Point {
            x: self.x + self.w * 0.5,
            y: self.y + self.h * 0.5,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Station {
    pub id: StopId,
    pub circle: Rect,
    pub text: Rect,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub points: Vec<Point>,
    pub connection: usize,
    pub arrow: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    pub bounds: Rect,
    pub text: String,
    pub target: Option<StopId>,
    pub connection: Option<usize>,
}
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    /// Storage order is also reading and keyboard order.
    pub stations: Vec<Station>,
    pub tracks: Vec<Track>,
    pub captions: Vec<Caption>,
    pub simple: Option<Simple>,
}

impl Layout {
    pub(super) fn place(plan: &Plan, m: Metrics, folded: &BTreeSet<String>) -> Self {
        let m = Metrics {
            width: m.width.max(64.),
            line: m.line.max(12.),
            em: m.em.max(9.),
        };
        let room = m.width - 32.;
        let columns = (room / m.column()).floor().clamp(1., 8.) as usize;
        let mut layout = Self {
            width: m.width,
            simple: plan.simple.or((columns == 1).then_some(Simple::Narrow)),
            ..Self::default()
        };
        let visible = |id: &usize| {
            plan.stops[*id]
                .part
                .as_ref()
                .is_none_or(|p| !folded.contains(p))
        };
        if layout.simple.is_some() {
            layout.ordered(plan, m, (0..plan.stops.len()).filter(visible));
            return layout;
        }
        let mut remaining = (0..plan.stops.len())
            .filter(visible)
            .collect::<BTreeSet<_>>();
        let mut previous = None;
        let mut start = 0;
        while start < plan.main.len() {
            let id = plan.main[start];
            let part = &plan.stops[id].part;
            let size = plan.main[start..]
                .iter()
                .take(columns)
                .take_while(|&&i| plan.stops[i].part == *part)
                .count();
            let row = &plan.main[start..start + size];
            start += size;
            if !visible(&id) {
                previous = None;
                continue;
            }
            let mut x0 = None;
            let top = layout.height;
            for (i, &id) in row.iter().enumerate() {
                remaining.remove(&id);
                let col = (room / row.len() as f32).min(m.column() * 1.45);
                let x = m.width * 0.5 + (i as f32 + 0.5 - row.len() as f32 * 0.5) * col;
                let point = layout.stop(id, m, x, top, col - 12.);
                if let Some((prior, from)) = previous
                    && let Some(connection) = plan.link(prior, id)
                {
                    if i == 0 {
                        let y = top - 12.;
                        layout.track(
                            connection,
                            true,
                            vec![
                                from,
                                Point {
                                    x: m.width - 8.,
                                    y: from.y,
                                },
                                Point { x: m.width - 8., y },
                                Point { x: 8., y },
                                Point { x: 8., y: point.y },
                                point,
                            ],
                        );
                    } else {
                        layout.track(connection, false, vec![from, point]);
                    }
                }
                x0.get_or_insert(layout.stations.len() - 1);
                previous = Some((id, point));
            }
            layout.height = top + m.pitch();
            let first = x0.unwrap();
            let points = layout.stations[first..]
                .iter()
                .map(|s| (s.id, s.circle.center()))
                .collect::<Vec<_>>();
            layout.arcs(plan, m, &points, &mut remaining);
            layout.height += 24.;
        }
        // Off-line work remains selectable with explicit connections,
        // even when there is no room to draw a branching track.
        layout.ordered(plan, m, remaining.into_iter());
        layout
    }

    fn stop(&mut self, id: usize, m: Metrics, x: f32, top: f32, w: f32) -> Point {
        let size = m.diameter();
        let circle = Rect {
            x: x - size / 2.,
            y: top + m.pitch() - size - 8.,
            w: size,
            h: size,
        };
        let text = Rect {
            x: x - w / 2.,
            y: top + 4.,
            w,
            h: m.line * 4.,
        };
        self.stations.push(Station { id, circle, text });
        circle.center()
    }
    fn track(&mut self, connection: usize, arrow: bool, points: Vec<Point>) {
        self.tracks.push(Track {
            points,
            connection,
            arrow,
        });
    }
    fn caption(
        &mut self,
        m: Metrics,
        text: String,
        target: Option<usize>,
        connection: Option<usize>,
    ) {
        let bounds = Rect {
            x: 16.,
            y: self.height + 4.,
            w: m.width - 32.,
            h: (m.line * 2.).max(40.),
        };
        self.height = bounds.bottom() + 6.;
        self.captions.push(Caption {
            bounds,
            text,
            target,
            connection,
        });
    }

    fn ordered(&mut self, plan: &Plan, m: Metrics, ids: impl Iterator<Item = usize>) {
        for id in ids {
            let d = m.diameter();
            if m.width - d - 40. < m.em * 6. {
                self.stop(id, m, m.width * 0.5, self.height, m.width - 16.);
                self.height += m.pitch();
            } else {
                let h = (m.line * 4.).max(d);
                let circle = Rect {
                    x: 14.,
                    y: self.height + 6. + (h - d) / 2.,
                    w: d,
                    h: d,
                };
                let text = Rect {
                    x: d + 28.,
                    y: self.height + 6.,
                    w: m.width - d - 40.,
                    h,
                };
                self.stations.push(Station { id, circle, text });
                self.height += h + 12.;
            }
            let exits = plan.outgoing(id).collect::<Vec<_>>();
            if exits.len() > 8 {
                self.caption(
                    m,
                    format!(
                        "{} possible connections · select this step for details",
                        exits.len()
                    ),
                    Some(id),
                    None,
                );
                continue;
            }
            for (k, c) in exits {
                let (to, target) = match &c.to {
                    Destination::Stop(t) => (
                        format!(
                            "{} {}",
                            if c.retry.is_some() { "Back to" } else { "To" },
                            plan.stops[*t].title
                        ),
                        Some(*t),
                    ),
                    Destination::Finish(_) => ("End of the run".into(), None),
                    Destination::Failure(_) => ("The run ends in failure".into(), None),
                    Destination::State(path) => (format!("To {path}"), None),
                };
                let words = plan.condition(c);
                self.caption(
                    m,
                    words.map_or_else(|| to.clone(), |w| format!("{to} · {w}")),
                    target,
                    Some(k),
                );
            }
        }
    }
}
impl Plan {
    pub(super) fn link(&self, source: usize, target: usize) -> Option<usize> {
        self.outgoing(source)
            .find(|(_, c)| c.to == Destination::Stop(target))
            .map(|(k, _)| k)
    }
    pub fn condition(&self, c: &Connection) -> Option<&str> {
        c.decisions
            .iter()
            .find_map(|&i| self.decisions[i].words.as_deref())
    }
}

/// Each return has a reserved label area. A longer span goes below
/// contained spans. For a crossing or another row, jump by name.
impl Layout {
    fn arcs(
        &mut self,
        p: &Plan,
        m: Metrics,
        points: &[(usize, Point)],
        remaining: &mut BTreeSet<usize>,
    ) {
        let position = |id| points.iter().position(|&(i, _)| id == i);
        let mut arcs = p
            .loops
            .iter()
            .enumerate()
            .filter_map(|(k, cycle)| {
                let x = position(cycle.origin)?;
                let y = position(cycle.target);
                let edge = p.connections.iter().position(|c| c.retry == Some(k))?;
                Some((x, y, edge, cycle))
            })
            .collect::<Vec<_>>();
        arcs.sort_by_key(|(x, y, _, _)| y.map_or(usize::MAX, |y| x.abs_diff(y)));
        let mut spans = Vec::new();
        let mut exits = vec![];
        let base = self.height;
        for (i, j, edge, cycle) in arcs {
            let to = cycle.target;
            let label = cycle.words();
            let jump = format!("Back to {} · {label}", p.stops[to].title);
            let Some(j) = j else {
                exits.push((edge, to, jump));
                continue;
            };
            let crossed = spans
                .iter()
                .any(|&(l, r, _)| l < j && j < r && r < i || j < l && l < i && i < r);
            if crossed
                || i < j
                || cycle.via.len() > 1
                || spans.iter().any(|&(l, r, _)| l == j && r == i)
            {
                exits.push((edge, to, jump));
                continue;
            }
            let top = spans
                .iter()
                .filter(|&&(l, r, _)| j <= r && i >= l)
                .map(|&(_, _, bottom)| bottom)
                .fold(base, f32::max);
            let (from, to_point) = (points[i].1, points[j].1);
            // The outer return may share its first or last stop with
            // a self-loop. Route around that loop's label and jobs in
            // the gutter, turning just below the main station.
            let half = ((m.width - 32.) / points.len() as f32).min(m.column() * 1.45) * 0.5;
            let arm = |at| {
                if i == j {
                    half - 14.
                } else if spans.iter().any(|&(l, r, _)| l == r && l == at) {
                    half - 1.
                } else {
                    0.
                }
            };
            let (l, r) = (to_point.x - arm(j), from.x + arm(i));
            let bounds = Rect {
                x: l + 14.,
                y: top + 6.,
                w: r - l - 28.,
                h: (2. * m.line).max(40.),
            };
            let mut y = bounds.bottom() + 13.;
            if bounds.w < m.em * 6. || !cycle.via.is_empty() && bounds.w < m.diameter() + 24. {
                exits.push((edge, to, jump));
                continue;
            }
            self.captions.push(Caption {
                bounds,
                text: label,
                target: Some(to),
                connection: Some(edge),
            });
            let mut line = vec![from];
            if r != from.x {
                line.extend([Point { x: from.x, y: base }, Point { x: r, y: base }]);
            }
            if let Some(&id) = cycle.via.first() {
                remaining.remove(&id);
                let middle = self.stop(id, m, (l + r) / 2., bounds.bottom(), bounds.w);
                y = middle.y;
                line.extend([Point { x: r, y }, middle]);
                self.track(p.link(cycle.origin, id).unwrap_or(edge), true, line);
                line = vec![middle];
            } else {
                line.push(Point { x: r, y });
            }
            line.push(Point { x: l, y });
            if l != to_point.x {
                line.extend([
                    Point { x: l, y: base },
                    Point {
                        x: to_point.x,
                        y: base,
                    },
                ]);
            }
            line.push(to_point);
            self.track(edge, true, line);
            let bottom = y + if cycle.via.is_empty() {
                14.
            } else {
                m.diameter() * 0.5 + 12.
            };
            self.height = self.height.max(bottom);
            spans.push((j, i, bottom));
        }
        for (edge, target, text) in exits {
            self.caption(m, text, Some(target), Some(edge));
        }
    }
}
impl Loop {
    pub fn words(&self) -> String {
        let mut s = String::from("Retry");
        if let Some(limit) = self.info.limit {
            s.push_str(&format!(" · limit {limit}"))
        }
        if let Some(n) = self.info.recorded {
            s.push_str(&format!(
                " · {n} {}",
                if n == 1 { "return" } else { "returns" }
            ))
        }
        s
    }
}
