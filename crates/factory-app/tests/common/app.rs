//! The app a UI test drives: [`Headless`], waiting for the app to be idle before each step that
//! acts on a view.

use std::{
    collections::{HashMap, HashSet},
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use nsh_core::{NodeId, PasteEvent, Point, Points};
use nsh_testing::{DragOptions, Headless, LayoutNode, Screen};

/// How long a step waits for the app to be idle before it acts, as long as the tests wait for
/// anything to show.
const IDLE_WAIT: Duration = Duration::from_secs(10);

/// How many times a step lets the app draw again before it acts, for an app that keeps drawing
/// (an animation).
const DRAWS: usize = 8;

/// How long [`App::poll_until`] waits for the app to draw something between looks.
const LOOK: Duration = Duration::from_millis(10);

/// How long [`App::wait_for_event`] waits for an event, as long as the tests wait for anything to
/// show.
const EVENT_WAIT: Duration = Duration::from_secs(10);

/// The app a UI test drives, which the start helpers give: [`Headless`], whose steps that act on a
/// view (`press`, `press_key`, `type_text` and the rest) first wait for the app to be idle and for
/// what its work changed to be drawn ([`App::wait_until_idle`]), then act.
///
/// A step acts on the view the test's copy of the screen shows, and the engine gets it without
/// answering. Work that ends and draws that part of the window again in between leaves it acting
/// on a view that has just gone, which nothing hears, and the test fails later on a wait that
/// seems to have nothing to do with it. So each step first waits until nothing in the app's work
/// in flight is busy ([`factory_store::WorkInFlight`]): background jobs, runs and chat turns
/// between their steps or saving their end, events on their way to the window, writes to the
/// database, installs. Work parked on something outside the app doesn't hold a step up: a step's
/// process, an agent replying, a gate or a question waiting for a person, a fake holding its call
/// in [`factory_store::wait_outside`]. Such work can end as a step goes, so a test holds it at a
/// gate of its own while it acts.
///
/// Where a test's fake or gate holds work on purpose without parking it, the steps would wait for
/// it: there the `_now` steps (`press_now`, `type_text_now`, …) act without waiting, and so does
/// every step a helper takes inside [`App::act_now`].
///
/// A wait that fails just after a step whose view has gone from the screen says so, naming the
/// step, so a lost press is told apart from a slow app. It never acts again for the test: the
/// first press may have counted.
///
/// It derefs to [`Headless`] for everything else.
pub struct App {
    app: Headless,
    /// The app's Bruk's account of its work in flight, for an app that runs one.
    work: Option<factory_store::WorkInFlight>,
    /// The events the app's Bruk published since it started, for an app that runs one.
    events: Option<factory_store::EventFeed>,
    /// Whether the steps wait for the app to be idle before they act: all but those inside
    /// [`App::act_now`].
    waiting: bool,
    /// The last step that acted, and the view it went to, for a wait that fails after it.
    acted: Option<Acted>,
    /// The focus ring followed since the last Tab or one-step focus check.
    outline: Arc<Mutex<Option<NodeId>>>,
}

/// A step that acted on a view.
struct Acted {
    /// The step, as `press("Save")`.
    step: String,
    selector: String,
    /// The view it went to, as the test's copy of the screen showed it.
    view: NodeId,
    /// Whether it went to the view that hears presses around the one `selector` names (a press).
    pressed: bool,
}

impl Deref for App {
    type Target = Headless;

    fn deref(&self) -> &Headless {
        &self.app
    }
}

impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Headless {
        &mut self.app
    }
}

/// The view of `screen` a step on `selector` goes to: the one that hears presses around the one it
/// names for a press, else the one it names. `None` when it names none, or several.
fn target(screen: &Screen, selector: &str, pressed: bool) -> Option<NodeId> {
    if pressed {
        screen.press_target(selector).ok().flatten()
    } else {
        screen.id(selector).ok()
    }
}

/// A view that takes presses, as [`App::keeps_pressables`] noted it.
struct Pressable {
    id: NodeId,
    /// What names it in a failure: its test id, else the texts in it.
    name: String,
}

/// The views of `screen` that take presses (and aren't disabled) in the view `within`, it
/// included, in tree order.
fn pressables(screen: &Screen, within: NodeId) -> Vec<Pressable> {
    let nodes = screen.layout_nodes();
    let mut children: HashMap<NodeId, Vec<&LayoutNode>> = HashMap::new();
    for node in &nodes {
        children.entry(node.parent).or_default().push(node);
    }
    let Some(root) = nodes.iter().find(|node| node.id == within) else {
        return Vec::new();
    };
    // Tree order: a view, then what it holds.
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if screen.press_target(&format!("view:{}", node.id)) == Ok(Some(node.id)) {
            found.push(Pressable {
                id: node.id,
                name: pressable_name(node, &children),
            });
        }
        if let Some(held) = children.get(&node.id) {
            stack.extend(held.iter().rev());
        }
    }
    found
}

/// What names `node` in a failure: `id:<its test id>`, else the texts in it, quoted.
fn pressable_name(node: &LayoutNode, children: &HashMap<NodeId, Vec<&LayoutNode>>) -> String {
    if let Some(test_id) = &node.test_id {
        return format!("id:{test_id}");
    }
    let mut texts = Vec::new();
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        if let Some(text) = &node.text {
            texts.push(text.text.text.trim().to_owned());
        }
        if let Some(held) = children.get(&node.id) {
            stack.extend(held.iter().rev());
        }
    }
    texts.retain(|text| !text.is_empty());
    if texts.is_empty() {
        format!("view:{}", node.id)
    } else {
        format!("{:?}", texts.join(" "))
    }
}

/// Each step, waiting for the app to be idle first, and its `_now` form, which acts at once.
/// A step on a view names its selector and whether it presses it (`press`) or acts on the view it
/// names (`view`); the others act on no view of their own (`none`). What follows `with` goes to the
/// step last, for options no test sets.
macro_rules! steps {
    ($(
        $(#[$doc:meta])*
        fn $name:ident / $now:ident ($($arg:ident: $ty:ty),*) on $on:tt $(with $options:expr)?;
    )*) => {$(
        $(#[$doc])*
        ///
        /// Waits for the app to be idle first ([`App::wait_until_idle`]).
        pub fn $name(&mut self, $($arg: $ty),*) -> Result<(), String> {
            if self.waiting {
                self.wait_until_idle()
                    .map_err(|err| format!("{}: {err}", stringify!($name)))?;
            }
            self.$now($($arg),*)
        }

        #[doc = concat!(
            "[`App::", stringify!($name), "`] at once, without waiting for the app to be idle, ",
            "for a test whose fake or gate holds work on purpose without parking it: a step that ",
            "waited would wait for it."
        )]
        pub fn $now(&mut self, $($arg: $ty),*) -> Result<(), String> {
            steps!(@acting self, $name, $on);
            let acted = self.app.$name($($arg),* $(, $options)?);
            self.acted_on_view_still_there();
            acted
        }
    )*};
    (@acting $self:ident, $name:ident, none) => {
        $self.acted = None;
    };
    (@acting $self:ident, $name:ident, ($selector:ident, press)) => {
        $self.acting(stringify!($name), $selector, true);
    };
    (@acting $self:ident, $name:ident, ($selector:ident, view)) => {
        $self.acting(stringify!($name), $selector, false);
    };
}

impl App {
    /// Take control of native dialogs before pressing the button. Otherwise
    /// Headless dismisses them as soon as they are presented.
    #[track_caller]
    pub fn open_alert(&mut self, selector: &str) -> nsh_core::AlertDialogRequest {
        self.answer_dialogs_myself();
        self.wait_for(selector).unwrap();
        self.press(selector).unwrap();
        self.pending_dialog()
            .expect("expected a native alert")
            .clone()
    }

    #[track_caller]
    pub fn choose_alert(&mut self, label: &str) {
        self.answer_dialog(nsh_testing::DialogAnswer::Press(label.to_owned()))
            .unwrap();
    }

    /// Reach a control by its NSH focus outline. A headless tap invokes a
    /// button without giving it keyboard focus. Screen only exposes a view's
    /// background and opacity, so read the outline in the mount batches.
    #[track_caller]
    pub fn tab_to(&mut self, selector: &str) {
        self.traverse_to("tab", selector, 100);
    }

    #[track_caller]
    pub fn shift_tab_to(&mut self, selector: &str) {
        self.traverse_to("shift+tab", selector, 100);
    }

    #[track_caller]
    pub fn assert_focus_after(&mut self, key: &str, selector: &str) {
        self.traverse_to(key, selector, 1);
    }

    #[track_caller]
    fn traverse_to(&mut self, key: &str, selector: &str, steps: usize) {
        self.wait_for(selector).unwrap();
        let target = self.screen().id(selector).unwrap();
        let outline = self.outline.clone();
        *outline.lock().unwrap() = None;
        self.observe(move |_, batch| {
            let mut current = outline.lock().unwrap();
            for item in &batch.items {
                match item {
                    nsh_core::MountItem::ViewStyle { id, style } if style.outline.is_visible() => {
                        *current = Some(*id);
                    }
                    nsh_core::MountItem::ViewStyle { id, .. }
                    | nsh_core::MountItem::Delete { id }
                        if *current == Some(*id) =>
                    {
                        *current = None;
                    }
                    _ => {}
                }
            }
        });
        for _ in 0..steps {
            self.press_key(key).unwrap();
            if *self.outline.lock().unwrap() == Some(target) {
                return;
            }
        }
        panic!("{key} never reached the focus ring of {selector}");
    }

    /// Follow the widget's own signal, including before the first arrow. Leave
    /// activation to the caller. Return the number of arrow presses.
    pub fn move_to(
        &mut self,
        control: &str,
        key: &str,
        expected: &str,
        limit: usize,
        current: impl Fn(&App) -> Option<String>,
    ) -> Result<usize, String> {
        assert!(matches!(key, "up" | "down" | "left" | "right"));
        self.wait_until_idle()?;
        for steps in 0..=limit {
            let item = current(self);
            if item.as_deref() == Some(expected) {
                return Ok(steps);
            }
            let context = || {
                format!(
                    "{control}: expected {expected}, last observed {item:?} after {steps} × {key}"
                )
            };
            if steps == limit {
                return Err(context());
            }
            self.press_key(key)
                .and_then(|()| self.wait_until_idle())
                .map_err(|err| format!("{}: {err}", context()))?;
        }
        unreachable!()
    }

    /// Check the ring observed since tabbing into a control, without moving.
    pub fn has_focus_ring(&self, selector: &str) -> bool {
        let id = self.screen().id(selector).unwrap();
        *self.outline.lock().unwrap() == Some(id)
    }

    /// Follow the focus ring after tabbing into a control.
    pub fn focus_to(
        &mut self,
        control: &str,
        key: &str,
        selector: &str,
        limit: usize,
    ) -> Result<usize, String> {
        self.move_to(control, key, selector, limit, |app| {
            let focused = (*app.outline.lock().unwrap())?;
            Some(app.describe_item(focused, selector, app.screen().id(selector).ok()))
        })
    }

    /// A command list keeps focus on its search field. Resolve the target on
    /// each step because the list mounts and recycles rows as it scrolls.
    pub fn highlight_to(
        &mut self,
        field: &str,
        selector: &str,
        limit: usize,
    ) -> Result<usize, String> {
        self.move_to(field, "down", selector, limit, |app| {
            let active = app.screen().active_descendant(field).unwrap()?;
            Some(app.describe_item(
                active,
                selector,
                app.screen().press_target(selector).unwrap(),
            ))
        })
    }

    fn describe_item(&self, id: NodeId, selector: &str, expected: Option<NodeId>) -> String {
        if Some(id) == expected {
            return selector.to_owned();
        }
        let view = format!("view:{id}");
        match self.screen().accessibility(Some(&view)).unwrap() {
            Some(item) => format!("{} ({view})", item.name),
            None => view,
        }
    }

    /// The app `app` runs, which runs no Bruk: its steps wait only for it to draw what changed.
    pub fn new(app: Headless) -> Self {
        Self {
            app,
            work: None,
            events: None,
            waiting: true,
            acted: None,
            outline: Arc::default(),
        }
    }

    /// The app `app` runs, whose Bruk keeps `work`, its account of its work in flight, which its
    /// steps wait on, and publishes the events `events` heard from its start.
    pub fn of_bruk(
        app: Headless,
        work: factory_store::WorkInFlight,
        events: factory_store::EventFeed,
    ) -> Self {
        Self {
            work: Some(work),
            events: Some(events),
            ..Self::new(app)
        }
    }

    /// The events the app's Bruk published since it started.
    pub fn events(&self) -> &factory_store::EventFeed {
        self.events
            .as_ref()
            .expect("the app runs a Bruk, which publishes its events")
    }

    /// Waits for the app's Bruk to publish an event `matches` takes, one that came already
    /// counting, and gives it; then lets the engine finish the change it came with, so what that
    /// changed is on the test's copy of the screen. An event is published on the UI thread during
    /// the change it names, so one settle is enough. The wait takes the event: the next wait for the
    /// same event waits for another ([`factory_store::EventFeed::wait_for`]).
    ///
    /// Fails once 10 s have passed without one, saying what came instead, and when the last step
    /// went to a view that has gone ([`App::explained`]).
    pub fn wait_for_event(
        &mut self,
        matches: impl FnMut(&factory_store::AppEvent) -> bool,
    ) -> Result<factory_store::AppEvent, String> {
        let event = self
            .events()
            .wait_for(EVENT_WAIT, matches)
            .map_err(|none| self.explained(none.to_string()))?;
        self.app.settle();
        Ok(event)
    }

    /// The app's Bruk's account of its work in flight.
    pub fn work_in_flight(&self) -> &factory_store::WorkInFlight {
        self.work
            .as_ref()
            .expect("the app runs a Bruk, which keeps an account of its work in flight")
    }

    /// Waits until the app is idle (nothing in its Bruk's work in flight is busy: a background
    /// job, a run or chat turn between its steps or saving its end, events on their way to the
    /// window, a write to the database) and has drawn what that work changed, again while drawing
    /// it starts more (a page that shows reads itself). What the test does next then acts on the
    /// screen as it stays. Each step that acts on a view does this first; a test calls it itself
    /// before it reads the screen or what the app saved.
    ///
    /// Work parked on something outside the app doesn't count: a step's process, an agent
    /// replying, a gate or a question waiting for a person, a fake holding its call in
    /// [`factory_store::wait_outside`]. Fails, naming what's still busy, once the app has been busy
    /// for 10 s, as with work a test's fake or gate holds without parking it: act with the `_now`
    /// steps while it does.
    pub fn wait_until_idle(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + IDLE_WAIT;
        let mut draws = 0;
        loop {
            if let Some(work) = &self.work {
                let left = deadline.saturating_duration_since(Instant::now());
                work.wait_until_idle(left).map_err(|still| {
                    format!(
                        "{still}\nIf the test holds this work on purpose (a fake or a gate), have \
                         the fake wait in `factory_store::wait_outside`, or act with the `_now` \
                         steps until it lets it go"
                    )
                })?;
            }
            let applied = self.app.applied();
            self.app.settle();
            let drew = self.app.applied() != applied;
            draws += usize::from(drew);
            let idle = self
                .work
                .as_ref()
                .is_none_or(factory_store::WorkInFlight::is_idle);
            // Bounded, for an app that keeps drawing (an animation).
            if idle && (!drew || draws >= DRAWS) {
                return Ok(());
            }
        }
    }

    /// Runs `steps` with each step acting at once, as the `_now` steps do, for a helper's steps
    /// while the test's fake or gate holds work on purpose without parking it.
    pub fn act_now<T>(&mut self, steps: impl FnOnce(&mut App) -> T) -> T {
        let waiting = std::mem::replace(&mut self.waiting, false);
        let done = steps(self);
        self.waiting = waiting;
        done
    }

    /// Notes that the step `name` is about to act on what `selector` names, for a wait that fails
    /// after it.
    fn acting(&mut self, name: &str, selector: &str, pressed: bool) {
        self.acted = target(self.app.screen(), selector, pressed).map(|view| Acted {
            step: format!("{name}({selector:?})"),
            selector: selector.to_owned(),
            view,
            pressed,
        });
    }

    /// Forgets the last step that acted if, now that it's done, its view is still there: only a
    /// view drawn again or taken away as the step went can have lost it, and a view the test's copy
    /// of the screen still shows was neither. One that goes later went after the step was heard.
    fn acted_on_view_still_there(&mut self) {
        if let Some(acted) = &self.acted
            && target(self.app.screen(), &acted.selector, acted.pressed) == Some(acted.view)
        {
            self.acted = None;
        }
    }

    steps! {
        /// [`Headless::press`].
        fn press / press_now(selector: &str) on (selector, press);
        /// [`Headless::press_at`].
        fn press_at / press_at_now(selector: &str, at: Point<Points>) on (selector, press);
        /// [`Headless::long_press`].
        fn long_press / long_press_now(selector: &str) on (selector, press);
        /// [`Headless::right_click`].
        fn right_click / right_click_now(selector: &str) on (selector, view);
        /// [`Headless::hover`].
        fn hover / hover_now(selector: &str) on (selector, view);
        /// [`Headless::drag`].
        fn drag / drag_now(selector: &str, by: Point<Points>) on (selector, view)
            with DragOptions::default();
        /// [`Headless::drag_and_hold`].
        fn drag_and_hold / drag_and_hold_now(selector: &str, by: Point<Points>) on (selector, view)
            with DragOptions::default();
        /// [`Headless::drop_held`].
        fn drop_held / drop_held_now() on none;
        /// [`Headless::drop_files`].
        fn drop_files / drop_files_now(selector: &str, uris: Vec<String>) on (selector, view);
        /// [`Headless::clear`].
        fn clear / clear_now(selector: &str) on (selector, view);
        /// [`Headless::type_text`].
        fn type_text / type_text_now(selector: &str, text: &str) on (selector, view);
        /// [`Headless::paste`].
        fn paste / paste_now(selector: &str, content: &PasteEvent) on (selector, view);
        /// [`Headless::submit`].
        fn submit / submit_now(selector: &str) on (selector, view);
        /// [`Headless::compose`].
        fn compose / compose_now(selector: &str, text: &str) on (selector, view);
        /// [`Headless::scroll`].
        fn scroll / scroll_now(selector: &str, distance: Points) on (selector, view);
        /// [`Headless::wheel`].
        fn wheel / wheel_now(selector: &str, delta: Point<Points>) on (selector, view);
        /// [`Headless::press_key`].
        fn press_key / press_key_now(keys: &str) on none;
        /// [`Headless::press_keys`].
        fn press_keys / press_keys_now(keys: &[&str]) on none;
        /// [`Headless::choose_menu_item`].
        fn choose_menu_item / choose_menu_item_now(label: &str) on none;
        /// [`Headless::close_menu`].
        fn close_menu / close_menu_now() on none;
        /// [`Headless::press_window_close`].
        fn press_window_close / press_window_close_now(id: &str) on none;
        /// [`Headless::back`].
        fn back / back_now() on none;
    }

    /// Notes the views that take presses in the part of the screen `within` names, it included,
    /// runs `change`, which lets a change that part doesn't show land and waits for it (a check
    /// of an agent, a run's end, a module's view drawn elsewhere), then waits for the app to be
    /// idle and to have drawn what it changed, and fails if any of those views was drawn again or
    /// taken away, naming each (BRUK-256). A press that came as one was drawn again would have
    /// gone to a view that had just gone, and nothing would have heard it.
    ///
    /// Gives what `change` gives. Fails too when `within` names no view, or several, or holds no
    /// view that takes presses, so the check always checks something.
    pub fn keeps_pressables<T>(
        &mut self,
        within: &str,
        change: impl FnOnce(&mut App) -> T,
    ) -> Result<T, String> {
        self.wait_until_idle()?;
        let root = self.app.screen().id(within)?;
        let noted = pressables(self.app.screen(), root);
        if noted.is_empty() {
            return Err(format!("`{within}` holds no view that takes presses"));
        }
        let changed = change(self);
        self.wait_until_idle()?;
        let screen = self.app.screen();
        let on_screen: HashSet<NodeId> = screen.layout_nodes().iter().map(|node| node.id).collect();
        let gone: Vec<&Pressable> = noted
            .iter()
            .filter(|pressable| !on_screen.contains(&pressable.id))
            .collect();
        if gone.is_empty() {
            return Ok(changed);
        }
        // One of the same name on screen now was drawn again; with none, it was taken away.
        let names_now: HashSet<String> = screen
            .id(within)
            .map(|root| pressables(screen, root))
            .unwrap_or_default()
            .into_iter()
            .map(|pressable| pressable.name)
            .collect();
        let listed: Vec<String> = gone
            .iter()
            .map(|pressable| {
                let what = if names_now.contains(&pressable.name) {
                    "drawn again"
                } else {
                    "taken away"
                };
                format!("{} ({what})", pressable.name)
            })
            .collect();
        Err(format!(
            "{} of the {} views that take presses in `{within}` didn't stay in place as a change \
             it doesn't show landed: {}. A press as the change landed would have gone to a view \
             that had just gone. Have each part read only what it shows (narrowing with \
             `computed`), keep a list's rows by key (`each`), and change text and styles in \
             place rather than drawing the part again.",
            gone.len(),
            noted.len(),
            listed.join(", ")
        ))
    }

    /// [`Headless::wait_for`], saying so when it fails after a step whose view has gone.
    pub fn wait_for(&mut self, selector: &str) -> Result<(), String> {
        let waited = self.app.wait_for(selector);
        self.explain(waited)
    }

    /// [`Headless::wait_for_within`], saying so when it fails after a step whose view has gone.
    pub fn wait_for_within(&mut self, selector: &str, timeout: Duration) -> Result<(), String> {
        let waited = self.app.wait_for_within(selector, timeout);
        self.explain(waited)
    }

    /// [`Headless::wait_for_gone`], saying so when it fails after a step whose view has gone.
    pub fn wait_for_gone(&mut self, selector: &str, timeout: Duration) -> Result<(), String> {
        let waited = self.app.wait_for_gone(selector, timeout);
        self.explain(waited)
    }

    /// [`Headless::wait_until`], saying so when it fails after a step whose view has gone.
    pub fn wait_until(
        &mut self,
        what: &str,
        timeout: Duration,
        done: impl Fn(&Screen) -> bool,
    ) -> Result<(), String> {
        let waited = self.app.wait_until(what, timeout, done);
        self.explain(waited)
    }

    /// Waits until `done` holds, looking again each time the app draws something, for `timeout` of
    /// real time at most, with the app's clock standing still (`Headless::next_change`): for what
    /// the screen doesn't show, such as what a fake was sent or what the app saved. Says so when it
    /// fails after a step whose view has gone.
    pub fn poll_until(
        &mut self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&Headless) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while !done(&self.app) {
            if Instant::now() >= deadline {
                let failure = format!("{what} never happened in {} ms", timeout.as_millis());
                return Err(self.explained(failure));
            }
            self.app.next_change(LOOK)?;
        }
        Ok(())
    }

    /// `waited`, the outcome of a wait, with its failure [`App::explained`].
    fn explain(&self, waited: Result<(), String>) -> Result<(), String> {
        waited.map_err(|failure| self.explained(failure))
    }

    /// `failure`, a wait's, saying so when the last step that acted went to a view the app drew
    /// again or took away as the step went: unless the step did that itself, the view had gone by
    /// the time the step reached it, and nothing heard the step. Only an engine that answers for
    /// each event can tell for sure (BRUK-257).
    pub fn explained(&self, failure: impl Into<String>) -> String {
        let failure = failure.into();
        let Some(acted) = &self.acted else {
            return failure;
        };
        let screen = self.app.screen();
        if screen
            .layout_nodes()
            .iter()
            .any(|node| node.id == acted.view)
        {
            return failure;
        }
        let Acted { step, selector, .. } = acted;
        let (what, now, done) = if target(screen, selector, acted.pressed).is_some() {
            ("drew again", "names a new one now", "draw it again")
        } else {
            ("took away", "matches nothing now", "take it away")
        };
        format!(
            "{failure}\n\nThe last step that acted, {step}, went to a view the app {what} as the \
             step went: `{selector}` {now}. If the step didn't {done} itself, the app did just \
             before the step reached it, so nothing heard the step: a lost step, not a slow app. \
             Steps wait for the app to be idle first, but not for work parked on something \
             outside the app (a step's process, an agent replying, a fake holding its call), \
             which can end as a step goes."
        )
    }
}
