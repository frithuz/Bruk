//! Where layout put the views on a test's screen, for checks that a long text stays inside its
//! row or card, wraps onto more lines, keeps to one line, or is cut with an ellipsis:
//! `Layout::of(app.screen())`, then ask it about the views selectors name.

use nsh_core::{ApproxTextEngine, EllipsizeMode, Points, TextEngine};
use nsh_testing::{LayoutNode, LayoutText, Screen};

/// A view's edges in the root's points, moved by the scroll views around it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edges {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Edges {
    pub fn width(&self) -> f32 {
        self.right - self.left
    }

    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }

    /// Whether it lies inside `outer`, on its edges or within them.
    pub fn is_inside(&self, outer: &Edges) -> bool {
        self.left >= outer.left
            && self.top >= outer.top
            && self.right <= outer.right
            && self.bottom <= outer.bottom
    }
}

/// The screen's layout as it stood when it was read: where each view is, and how its text was
/// broken into lines.
pub struct Layout<'a> {
    screen: &'a Screen,
    nodes: Vec<LayoutNode>,
}

impl<'a> Layout<'a> {
    pub fn of(screen: &'a Screen) -> Self {
        Self {
            screen,
            nodes: screen.layout_nodes(),
        }
    }

    /// The one view `selector` names, as laid out.
    fn node(&self, selector: &str) -> &LayoutNode {
        let id = self
            .screen
            .id(selector)
            .unwrap_or_else(|err| panic!("{selector}: {err}"));
        self.nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap_or_else(|| panic!("{selector} isn't laid out"))
    }

    /// The text of the text view `selector` names, as laid out.
    fn text(&self, selector: &str) -> &LayoutText {
        self.node(selector)
            .text
            .as_ref()
            .unwrap_or_else(|| panic!("{selector} isn't a text view"))
    }

    /// Where layout put the one view `selector` names.
    pub fn edges(&self, selector: &str) -> Edges {
        let bounds = self.node(selector).bounds;
        let (left, top) = (bounds.origin.x.0, bounds.origin.y.0);
        Edges {
            left,
            top,
            right: left + bounds.size.width.0,
            bottom: top + bounds.size.height.0,
        }
    }

    /// Asserts that the view `inner` names lies inside the one `outer` names, so nothing of it
    /// runs past the other's edges.
    pub fn assert_inside(&self, inner: &str, outer: &str) {
        let (inside, around) = (self.edges(inner), self.edges(outer));
        assert!(
            inside.is_inside(&around),
            "{inner} {inside:?} isn't inside {outer} {around:?}"
        );
    }

    /// Asserts that the view `inner` names runs past neither side of the one `outer` names, whatever
    /// it does above or below them: for a view a scroll view can move past the other's top or
    /// bottom, such as a card in a window too short to show all of a page.
    pub fn assert_within_sides(&self, inner: &str, outer: &str) {
        let (inside, around) = (self.edges(inner), self.edges(outer));
        assert!(
            inside.left >= around.left && inside.right <= around.right,
            "{inner} {inside:?} runs past the sides of {outer} {around:?}"
        );
    }

    /// How many lines the text view `selector` names is broken onto at the width layout gave it,
    /// with the engine headless apps lay text out with (`ApproxTextEngine`). Its own line breaks
    /// count, and a line limit caps it.
    pub fn lines(&self, selector: &str) -> usize {
        let laid_out = self.text(selector);
        let text = &laid_out.text;
        let engine = ApproxTextEngine;
        let prepared = engine.prepare(text);
        // Each of its own lines unwrapped, as many as its limit shows.
        let mut own_lines = text.text.split('\n').count();
        if text.max_lines > 0 {
            own_lines = own_lines.min(text.max_lines as usize);
        }
        let line = engine.measure(&prepared, None).height.0 / own_lines as f32;
        // A text that doesn't wrap is laid out with no width to wrap at, as the core does.
        let width = (!text.no_wrap).then_some(laid_out.content.size.width);
        (engine.measure(&prepared, width).height.0 / line).round() as usize
    }

    /// Asserts that the text view `selector` names spans more than one line: it wraps rather than
    /// running past the room it was given.
    pub fn assert_wraps(&self, selector: &str) {
        let lines = self.lines(selector);
        assert!(lines > 1, "{selector} is on {lines} line, not wrapped");
    }

    /// Asserts that the text view `selector` names keeps to one line, and that its box is wide
    /// enough for all of it: not wrapped, not cut with an ellipsis, not running past its box.
    pub fn assert_one_line(&self, selector: &str) {
        let lines = self.lines(selector);
        assert_eq!(lines, 1, "{selector} is on {lines} lines");
        let (needs, has) = self.line_width(selector);
        assert!(
            needs <= has,
            "{selector} needs {needs:?} for its line, and has {has:?}"
        );
    }

    /// Asserts that the text view `selector` names shows each of its lines whole: each line its
    /// line breaks start keeps to one line, and its box is wide enough for the widest, so none is
    /// wrapped, cut with an ellipsis or running past its box.
    pub fn assert_lines_whole(&self, selector: &str) {
        let own = self.text(selector).text.text.split('\n').count();
        let lines = self.lines(selector);
        assert_eq!(lines, own, "{selector} is on {lines} lines, not its {own}");
        let (needs, has) = self.line_width(selector);
        assert!(
            needs <= has,
            "{selector} needs {needs:?} for its widest line, and has {has:?}"
        );
    }

    /// Asserts that the view `scroll` names scrolls sideways as far as the view `inner` names
    /// reaches: it's a scroll view that scrolls sideways, with content at least as wide as from its
    /// left edge to the right edge of `inner`.
    pub fn assert_scrolls_sideways_to(&self, scroll: &str, inner: &str) {
        let scrolling = self
            .node(scroll)
            .scroll
            .as_ref()
            .unwrap_or_else(|| panic!("{scroll} isn't a scroll view"));
        assert!(scrolling.horizontal, "{scroll} doesn't scroll sideways");
        let content = scrolling
            .content_size
            .unwrap_or_else(|| panic!("{scroll}'s content isn't laid out"));
        let reach = self.edges(inner).right - self.edges(scroll).left;
        assert!(
            content.width.0 >= reach,
            "{scroll}'s content is {content:?}, short of {inner}, {reach} from its left edge"
        );
    }

    /// Asserts that the text view `selector` names keeps to one line too short for all of it,
    /// cut with an ellipsis where `mode` says: at its end, or in its middle.
    pub fn assert_truncated(&self, selector: &str, mode: EllipsizeMode) {
        let text = &self.text(selector).text;
        assert_eq!(text.max_lines, 1, "{selector} isn't kept to one line");
        assert_eq!(text.ellipsize, mode, "{selector}");
        let (needs, has) = self.line_width(selector);
        assert!(
            needs > has,
            "{selector} needs {needs:?} for its line and has {has:?}: nothing is cut"
        );
    }

    /// The width the text view `selector` names needs for all of it on one line, and the width of
    /// its box.
    fn line_width(&self, selector: &str) -> (Points, Points) {
        let laid_out = self.text(selector);
        let engine = ApproxTextEngine;
        let needs = engine.measure(&engine.prepare(&laid_out.text), None).width;
        (needs, laid_out.content.size.width)
    }
}

/// A selector for the text that reads `text` exactly, also one that starts with a slash, such as
/// an absolute path, which a plain `text:` would take for a regex.
pub fn text_reading(text: &str) -> String {
    let mut pattern = String::new();
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    format!("text:/^{pattern}$/")
}
