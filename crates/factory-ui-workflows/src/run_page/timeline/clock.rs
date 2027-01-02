use super::*;
use chrono::{DateTime, Local, TimeZone, Timelike};
use nsh_core::platform::HourCycle;

fn stamp(t: i64) -> Option<DateTime<Local>> {
    Some(DateTime::from_timestamp_millis(t)?.with_timezone(&Local))
}
fn format_clock(t: DateTime<Local>, cycle: HourCycle, precision: bool) -> String {
    let hour = t.hour();
    let hour = match cycle {
        HourCycle::H11 => (hour % 12).to_string(),
        HourCycle::H12 => t.hour12().1.to_string(),
        HourCycle::H23 => format!("{hour:02}"),
        HourCycle::H24 => format!("{:02}", if hour == 0 { 24 } else { hour }),
    };
    let suffix = if cycle.twelve_hour() {
        t.format(" %p").to_string()
    } else {
        String::new()
    };
    let minutes = t.format(if precision { ":%M:%S" } else { ":%M" });
    format!("{hour}{minutes}{suffix}")
}
fn time(ms: i64, seconds: bool) -> String {
    stamp(ms)
        .map(|t| format_clock(t, nsh_core::element::locale_settings().hour_cycle, seconds))
        .unwrap_or_else(|| "Not recorded".into())
}
pub(super) fn full(ms: i64) -> String {
    let Some(t) = stamp(ms) else {
        return "Not recorded".into();
    };
    format!("{} · {}", t.format("%b %-d, %Y"), time(ms, true))
}
pub(super) fn through(board: Board, date: bool) -> String {
    let outcome = board.page.run.with(|r| {
        if r.execution_state.is_terminal() {
            r.execution_state.label()
        } else {
            "Now"
        }
    });
    let at = board
        .time
        .with(|t| t.through)
        .map(|ms| if date { full(ms) } else { time(ms, true) })
        .unwrap_or_else(|| "End time not recorded".into());
    format!("{outcome} · {at}")
}

// Measure the axis in points, then place ticks at times on the
// uncompressed track. Reserve both ends before adding inner labels.
fn ticks(a: &Axis, w: f32, tail: String) -> View {
    let seconds = a.last.abs_diff(a.first) < 5 * 60_000;
    let first = stamp(a.first)
        .map(|t| format!("{} · {}", t.format("%b %-d"), time(a.first, seconds)))
        .unwrap_or_default();
    let mut header = view()
        .min_w(px(0.))
        .w(px(w))
        .gap(px(3.))
        .role(AccessibilityRole::ColumnHeader)
        .test_id("rp-axis");
    let mut label = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .min_w(px(0.))
        .gap(px(4.))
        .child(inspector::body(first))
        .child(
            view()
                .max_w(relative(1.))
                .rounded(px(10.))
                .bg(palette::text_primary())
                .px(px(8.))
                .py(px(3.))
                .child(
                    text(tail)
                        .test_id("rp-through")
                        .shrink_and_wrap()
                        .text_size(px(13.))
                        .text_color(palette::canvas_bg())
                        .font_weight(FontWeight::SEMIBOLD),
                ),
        );
    let scale = nsh_core::element::font_scaling()
        .multiplier(px(13.))
        .max(1.);
    let n = ((w / scale - 310.) / 104.).floor() as i64;
    let mut reserved = 137. * scale;
    for i in 1..=n {
        let Some(t) = a
            .last
            .checked_sub(a.first)
            .map(|d| a.first + d / (n + 1) * i)
        else {
            continue;
        };
        let x = a.position(t, w);
        if x < reserved + 46. * scale
            || x > w - 230. * scale
            || a.gaps.iter().any(|g| t >= g.from && t <= g.to)
        {
            continue;
        }
        label = label.child(
            view()
                .absolute()
                .left(px(x - 47. * scale))
                .w(px(94. * scale))
                .top(px(4.))
                .child(inspector::body(time(t, seconds)).text_center()),
        );
        reserved = x + 48. * scale;
    }
    header = header.child(label);
    if let (Some(mut date), Some(last)) = (
        stamp(a.first).map(|t| t.date_naive()),
        stamp(a.last).map(|t| t.date_naive()),
    ) {
        // Keep local day changes discoverable even for a very long run.
        let mut dates = vec![];
        while date < last && dates.len() < 8 {
            let Some(next) = date.succ_opt() else {
                break;
            };
            date = next;
            if let Some(midnight) = date
                .and_hms_opt(0, 0, 0)
                .and_then(|t| Local.from_local_datetime(&t).earliest())
            {
                let start = midnight.timestamp_millis();
                dates.push((
                    a.position(start, w),
                    format!("{} · {}", date.format("%b %-d"), time(start, false)),
                ));
            }
        }
        if date < last {
            dates.push((w, last.to_string()));
        }
        for (x, name) in dates {
            header = header.child(
                view()
                    .ml(px((x - 53.).clamp(0., (w - 135.).max(0.))))
                    .child(inspector::body(name).test_id("rp-day")),
            );
        }
    }
    header
}
pub(super) fn header(board: Board) -> View {
    view()
        .role(AccessibilityRole::Row)
        .flex_row()
        .flex_wrap()
        .min_w(px(0.))
        .items_center()
        .py(px(6.))
        .child(
            view()
                .w(move || px(board.columns.get().who))
                .child(inspector::label("Who").role(AccessibilityRole::ColumnHeader)),
        )
        .child(dynamic(move || {
            let tail = through(board, false);
            board.time.with(|t| {
                t.axis
                    .as_ref()
                    .map(|a| ticks(a, board.columns.get().track, tail))
            })
        }))
        .child(ahead::column(board))
}

pub(super) fn precise(ms: u64) -> String {
    let mut parts = vec![];
    for (n, unit) in [
        (ms / 3_600_000, "h"),
        (ms / 60_000 % 60, "m"),
        (ms / 1000 % 60, "s"),
        (ms % 1000, " ms"),
    ] {
        if n > 0 {
            parts.push(format!("{n}{unit}"))
        }
    }
    if parts.is_empty() {
        "0 ms".into()
    } else {
        parts.join(" ")
    }
}

pub(super) fn notes(board: Board) -> impl IntoElement {
    let notes = computed(move || {
        board.time.with(|t|{
        let mut notes=vec![];
        if let Some(a)=&t.axis{
            let w=board.columns.get().track;
            if t.rows.iter().any(|r|r.place(a,w,bars::min_width()).iter().any(|p|p.minimum)){
                notes.push("Bars marked * are widened for reading. The line inside marks the measured span.".to_owned());
            }
            for (i,g) in a.gaps.iter().enumerate(){
                notes.push(format!("Break {} · {} to {} · {} elapsed · time compressed",i+1,full(g.from),full(g.to),precise(g.to.abs_diff(g.from))));
            }
            if t.through.is_some_and(|end|end<a.last){
                notes.push("The clock changed. The recorded end precedes the last recorded work.".to_owned());
            }
        }
        notes
    })
    });
    dynamic(move || {
        let notes = notes.get();
        if notes.is_empty() {
            return None;
        }
        let mut lines = view().min_w(px(0.)).gap(px(5.)).test_id("rp-scale-notes");
        for note in notes {
            lines = lines.child(inspector::body(note));
        }
        Some(lines)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_the_system_hour_cycle() {
        let t = Local.with_ymd_and_hms(2026, 11, 5, 0, 9, 12).unwrap();
        assert_eq!(format_clock(t, HourCycle::H12, false), "12:09 AM");
        assert_eq!(format_clock(t, HourCycle::H23, false), "00:09");
        assert_eq!(format_clock(t, HourCycle::H24, true), "24:09:12");
        assert_eq!(format_clock(t, HourCycle::H11, true), "0:09:12 AM");
    }
}
