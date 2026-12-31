// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! A session in the terminal: the terminal taken over and asked what it
//! shows, the viewer brought up off screen at the frame that fits, and then
//! the loop — the person's gestures to the viewer, the viewer's finished
//! frames to the terminal — until the person quits.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use tuile_viewer::offscreen::{self, Asked, Chosen, OffscreenStart, OffscreenViewer, SeaShown};
use tuile_viewer::ViewerHost;

use crate::chrome::{self, Placed, StatsMode};
use crate::encode::Encoder;
use crate::input::{gesture_in, Gesture, PanelAction};
use crate::menu::{self, Level};
use crate::options::{usage, Options};
use crate::output::{Output, TerminalSize};
use crate::pace::{waves_wait, Pace};
use crate::screen::{Guard, ProcessModes};
use crate::stats::{EngineSplit, FrameTimes, Stats};
use crate::writer::{Done, Job, Picked, Writer};

/// Exit codes, as the window's viewer has them.
const EXIT_FAILED: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// Runs the globe in this terminal for `host`, from the command line to the
/// terminal given back, and ends the process.
pub fn main(host: impl ViewerHost + 'static) -> ! {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let host: Arc<dyn ViewerHost> = Arc::new(host);
    let (options, rest) = match crate::options::split(&args) {
        Ok(split) => split,
        Err(why) => usage_error(&why),
    };
    if options.help {
        // The help never waits on a configuration file, which may be the
        // very thing that is wrong.
        let flags = ["--help".to_owned()];
        match offscreen::from_command_line(host, &flags, crate::options::CONFIG_FILE) {
            Ok(Asked::Help(viewer)) => help(viewer.as_bytes()),
            _ => help(&[]),
        }
    }
    let start = match offscreen::from_command_line(host, &rest, crate::options::CONFIG_FILE) {
        Ok(Asked::Start(start)) => *start,
        Ok(Asked::Help(viewer)) => help(viewer.as_bytes()),
        Ok(Asked::Refused(why)) => {
            eprintln!("tuile: {why}");
            std::process::exit(EXIT_USAGE)
        }
        Err(why) => usage_error(&why),
    };
    match run(&options, start) {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            // `run` is over, so the terminal is back on its main screen (its
            // guard is dropped). stderr is still the log's, though, where
            // `run` diverted it while the picture was up: printed there, the
            // reason left a session that ended at once with nothing on the
            // screen. Put it back, then say it.
            tracing::error!("{error:#}");
            crate::screen::restore_stderr();
            eprintln!("Error: {error:#}");
            std::process::exit(EXIT_FAILED)
        }
    }
}

fn help(viewer: &[u8]) -> ! {
    print!("{}", usage());
    let _ = std::io::stdout().write_all(viewer);
    std::process::exit(0)
}

fn usage_error(why: &str) -> ! {
    eprintln!("{why}\n\n{}", usage());
    std::process::exit(EXIT_USAGE)
}

/// The session: see the module.
fn run(options: &Options, mut start: OffscreenStart) -> anyhow::Result<()> {
    let log = open_log(options.log.as_deref())?;
    let mut guard = Guard::take(std::io::stdout(), ProcessModes).context("the terminal")?;
    crate::screen::give_back_on_panic();
    #[cfg(unix)]
    crate::screen::divert_stderr(&log).context("stderr")?;
    let answers = ask_the_terminal(options);
    let output = crate::probe::choose(
        &answers,
        &crate::probe::Hints::from_environment(),
        options.output,
        options.colours,
    );
    tracing::info!(?answers, output = output.name(), "the terminal");
    let mut ui = Ui {
        asked: options.stats,
        help: false,
        placed: Placed::new(output, measure(&answers), options.max_size, options.stats),
        credits: String::new(),
        sea: SeaShown::Off,
        panel: None,
        listing: Listing::default(),
        budget: BudgetUi::default(),
        cursor: 0,
        typed: String::new(),
        copied: None,
        budget_line: None,
    };
    status(
        guard.out(),
        &ui.placed,
        &format!("starting the globe · {}", output.name()),
    )?;
    start.size = ui.placed.layout.frame;
    start.adapter = options.adapter;
    let mut viewer = OffscreenViewer::start(start).context("the viewer")?;
    // The credits are written as text under the picture (`chrome`), whatever
    // its size: a bar in the frame would say them twice, and at a frame of
    // a few dozen pixels take a third of it.
    viewer.draw_credits_bar(false);
    let adapter = viewer.adapter().unwrap_or_else(|| "an adapter".to_owned());
    viewer
        .pipeline(options.readback_depth)
        .map_err(anyhow::Error::msg)
        .context("the readback")?;
    tracing::info!(%adapter, frame = ?ui.placed.layout.frame, "drawing");
    let writer = Writer::spawn(
        Encoder::new(output),
        std::io::stdout(),
        options.dump_frames.clone(),
    )
    .context("the writer thread")?;
    let mut stream = Stream {
        writer,
        output,
        pace: Pace::new(options.max_fps),
        stats: Stats::default(),
        last_handoff: Instant::now(),
        last_end: None,
        gap: EngineSplit::default(),
        spare: Vec::new(),
        adapter,
        captures: Captures::new(options.captures.clone()),
        heard: None,
        clipboard: crate::clipboard::takes_it(&answers),
        panel_at: None,
        acted: false,
    };
    // The links of the command line, in order, as the window carries out a
    // link it opens; one it cannot do ends the session before it shows
    // anything more, by name. Only the action is logged, never the query.
    for link in &options.links {
        tracing::info!(action = %link_action(link), "a link of the command line");
        viewer
            .apply_link(link)
            .map_err(|why| anyhow::anyhow!("the link {} is refused: {why}", link_action(link)))?;
    }
    let ended = loop {
        let measured = Measured {
            output,
            answers: &answers,
            options,
        };
        let taking = Instant::now();
        let ended = take_gestures(&mut viewer, &mut ui, &mut stream, &measured)?;
        stream.gap.gestures += taking.elapsed();
        if let Some(why) = ended {
            break why;
        }
        refresh_credits(&mut viewer, &mut ui, &mut stream, &measured)?;
        refresh_panel(&mut viewer, &mut ui, &mut stream, &measured);
        refresh_sea(&viewer, &mut ui, &mut stream);
        stream.noted(&ui);
        stream.hear(viewer.said(), &ui);
        ui.budget_line = viewer.budget_line();
        let held = stream.holds_the_waves(viewer.only_waves_move());
        if !held && stream.pace.due(Instant::now()) {
            stream.acted = false;
            match viewer.turn() {
                Some(picture) => stream.send(picture, &ui),
                None => stream.gap.add_turn(viewer.split()),
            }
        }
        stream.collect()?;
        if let Some(why) = viewer.ended() {
            break why;
        }
        let waiting = Instant::now();
        // A frame just drawn means the next is due: no wait for input in
        // between, unless a cap holds it back — or the waves, the link.
        let sleep = if held {
            viewer.refresh()
        } else {
            stream
                .pace
                .until_due(Instant::now())
                .unwrap_or_else(|| viewer.wake())
        };
        crossterm::event::poll(sleep)?;
        stream.gap.poll += waiting.elapsed();
    };
    // The writer finishes the job it holds before anything else is written
    // to the terminal.
    stream.finish()?;
    tracing::info!(ended, frames = stream.stats.frames, "the session ends");
    if stream.stats.frames > 0 {
        tracing::info!(adapter = %stream.adapter, "where the time went\n{}", stream.stats.report());
    }
    status(guard.out(), &ui.placed, "closing the session")?;
    // The last view, as a link that starts the next session from it.
    let link = viewer.link();
    let budget = viewer.budget().map(|sample| sample.summary());
    drop(viewer);
    guard.give_back();
    crate::screen::restore_stderr();
    println!("{link}");
    // On the main screen, after the picture and after stderr is back (the
    // order of a failed start): where each frame's time went. On stderr,
    // never stdout, which stays free for what a script reads.
    // `--stats off` asks for no figures, here as on the screen.
    if let Some(report) = exit_report(&stream, options.stats) {
        let _ = writeln!(std::io::stderr(), "{report}");
    }
    if let Some(line) = budget {
        let _ = writeln!(std::io::stderr(), "{line}");
    }
    if ui.budget.redraws > 0 {
        tracing::info!(
            redraws = ui.budget.redraws,
            mean_us = ui.budget.spent.as_micros() / u128::from(ui.budget.redraws),
            "the budget panel's redraws"
        );
    }
    Ok(())
}

/// What is written on stderr when the session ends: the output and adapter,
/// then the stages. Nothing when no frame was sent, nor under `--stats off`.
fn exit_report(stream: &Stream, asked: StatsMode) -> Option<String> {
    (stream.stats.frames > 0 && asked != StatsMode::Off).then(|| {
        format!(
            "{} on {}: {}",
            stream.output.name(),
            stream.adapter,
            stream.stats.report()
        ) + &stream.stats.draw_report()
    })
}

/// The log file, or nowhere.
fn open_log(path: Option<&Path>) -> anyhow::Result<std::fs::File> {
    let Some(path) = path else {
        return std::fs::OpenOptions::new()
            .write(true)
            .open(null_device())
            .context("the null device");
    };
    let file = std::fs::File::create(path).with_context(|| format!("{}", path.display()))?;
    let writer = file.try_clone()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(writer))
        .init();
    Ok(file)
}

fn null_device() -> PathBuf {
    PathBuf::from(if cfg!(windows) { "NUL" } else { "/dev/null" })
}

#[cfg(unix)]
fn ask_the_terminal(options: &Options) -> crate::probe::Answers {
    crate::probe::ask(&mut crate::probe::Stdio, options.patience)
}

#[cfg(not(unix))]
fn ask_the_terminal(_options: &Options) -> crate::probe::Answers {
    crate::probe::Answers::default()
}

/// The terminal's cells and pixels: the kernel's window size, else what the
/// terminal answered.
fn measure(answers: &crate::probe::Answers) -> TerminalSize {
    let window = crossterm::terminal::window_size().ok();
    let (cols, rows) = window
        .as_ref()
        .map(|w| (w.columns, w.rows))
        .or_else(|| crossterm::terminal::size().ok())
        .unwrap_or((1, 1));
    let said = window
        .as_ref()
        .map(|w| (u32::from(w.width), u32::from(w.height)))
        .filter(|(w, h)| *w > 0 && *h > 0);
    let from_cells = answers
        .cell
        .map(|(w, h)| (w * u32::from(cols), h * u32::from(rows)));
    TerminalSize {
        cols,
        rows,
        pixels: crate::output::first_measure(cols, rows, [said, answers.text_area, from_cells]),
    }
}

/// Every gesture waiting, carried out; why the session ends, if one ends it.
/// What a new layout is made from on a resize.
struct Measured<'a> {
    output: Output,
    answers: &'a crate::probe::Answers,
    options: &'a Options,
}

/// What is on the screen besides the picture: the status the person asked
/// for, the help page, and where all of it sits.
struct Ui {
    asked: StatsMode,
    help: bool,
    placed: Placed,
    /// Whose pictures these are, as the application says: shown under the
    /// picture in every mode.
    credits: String,
    /// What there is of the procedural sea, for the status line.
    sea: SeaShown,
    /// The panel open under the picture, if any: one at a time.
    panel: Option<Panel>,
    /// What the panel lists, and what is marked in it.
    listing: Listing,
    /// The budget views: the one shown, and the signals they are from.
    budget: BudgetUi,
    /// The panel's line under the cursor.
    cursor: usize,
    /// The link being typed or pasted ([`Panel::Paste`]).
    typed: String,
    /// The last link copied here.
    copied: Option<String>,
    /// The budget's line, while it is asked for.
    budget_line: Option<String>,
}

/// The panels: lists and tables in rows under the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Panel {
    /// The imagery layers: one is drawn.
    Layers,
    /// The 3D Tiles tilesets: each on or off.
    Tilesets,
    /// The graphics budget, as text: one of its views at a time.
    Budget,
    /// The viewers' shared menu.
    Menu(Level),
    /// A link, printed for a terminal that has no clipboard to give.
    Link,
    /// A link asked for: typed, or pasted by the terminal.
    Paste,
}

impl Panel {
    /// Where Esc leads: out of a section to the sections, else out of the
    /// panel.
    fn back(self) -> Option<Self> {
        match self {
            Self::Menu(Level::Lines(_)) => Some(Self::Menu(Level::Sections)),
            _ => None,
        }
    }

    /// The panel after this one: layers, 3D Tiles, the budget, none.
    fn next(panel: Option<Self>) -> Option<Self> {
        match panel {
            None => Some(Self::Layers),
            Some(Self::Layers) => Some(Self::Tilesets),
            Some(Self::Tilesets) => Some(Self::Budget),
            Some(Self::Budget | Self::Menu(_) | Self::Link | Self::Paste) => None,
        }
    }
}

/// The rows the budget panel takes at most: a view longer than that
/// scrolls.
const BUDGET_ROWS: usize = 12;

/// The least time between two redraws of the budget panel: the signals are
/// published every half second, and the panel follows no faster.
const BUDGET_EVERY: Duration = Duration::from_millis(500);

/// The budget panel's state.
#[derive(Default)]
struct BudgetUi {
    /// The view shown.
    view: usize,
    /// The signals the views are written from, and those before them.
    sample: Option<tuile_viewer::offscreen::BudgetSample>,
    before: Option<tuile_viewer::offscreen::BudgetSample>,
    /// The views, written for the columns there were.
    views: Vec<(&'static str, Vec<String>)>,
    cols: u16,
    /// When the panel was last drawn from new signals.
    drawn: Option<Instant>,
    /// What the redraws cost, in all.
    spent: Duration,
    redraws: u32,
}

impl BudgetUi {
    /// Opened again: its first view, from new signals.
    fn start_again(&mut self) {
        self.view = 0;
        self.sample = None;
        self.before = None;
    }

    /// Reads the signals again: whether the views changed. Never more than
    /// every [`BUDGET_EVERY`], and only when the published signals did.
    fn refresh(&mut self, viewer: &OffscreenViewer, cols: u16, now: Instant) -> bool {
        if self
            .drawn
            .is_some_and(|at| now.duration_since(at) < BUDGET_EVERY)
        {
            return false;
        }
        let Some(sample) = viewer.budget() else {
            return false;
        };
        let moved = match &self.sample {
            Some(old) => !old.same_as(&sample),
            None => true,
        };
        if !moved && self.cols == cols {
            return false;
        }
        let started = Instant::now();
        if moved {
            self.before = self.sample.take();
        }
        self.views = sample.views(self.before.as_ref(), usize::from(cols));
        self.sample = Some(sample);
        self.cols = cols;
        self.drawn = Some(now);
        self.spent += started.elapsed();
        self.redraws += 1;
        true
    }

    /// The panel's title and lines, the view's and the top row scrolled to.
    fn lines(&self) -> Vec<(String, String)> {
        match self.views.get(self.view) {
            Some((_, lines)) => lines.iter().map(|l| (l.clone(), String::new())).collect(),
            None => vec![(
                "the budget has published nothing yet".to_owned(),
                String::new(),
            )],
        }
    }

    fn title(&self) -> String {
        let name = self.views.get(self.view).map_or("", |(name, _)| name);
        format!(
            "budget {name} {}/{}: b next, Esc close",
            self.view + 1,
            self.views.len().max(1)
        )
    }
}

impl Panel {
    fn title(self, ui: &Ui) -> String {
        match self {
            Self::Layers => chrome::LAYERS_TITLE.to_owned(),
            Self::Tilesets => chrome::TILESETS_TITLE.to_owned(),
            Self::Budget => ui.budget.title(),
            Self::Menu(level) => menu::title(&ui.listing.menu, level),
            Self::Link => "link to this view · Esc close".to_owned(),
            Self::Paste => "paste a link · Enter go, Esc close".to_owned(),
        }
    }

    /// Whether the lines are numbered choices, else text.
    fn numbered(self) -> bool {
        !matches!(self, Self::Budget | Self::Link | Self::Paste)
    }
}

/// The lines of the open panel, as the application says them now.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Listing {
    /// Each line's name and what is said of it.
    items: Vec<(String, String)>,
    /// The lines marked: the layer drawn, the tilesets on.
    marked: Vec<usize>,
    /// The asset number of each line of the 3D Tiles panel.
    assets: Vec<i64>,
    /// The shared menu the lines are from.
    menu: Vec<offscreen::MenuSection>,
}

impl Listing {
    /// The 3D Tiles panel's lines: asset number, name, on or off.
    fn tilesets(tilesets: &[(i64, String, bool)]) -> Self {
        let mut items: Vec<(String, String)> = tilesets
            .iter()
            .map(|(asset, name, _)| (name.clone(), format!("asset {asset}")))
            .collect();
        if items.is_empty() {
            items.push(("none on offer from this host".to_owned(), String::new()));
        }
        Self {
            items,
            marked: (0..tilesets.len()).filter(|&n| tilesets[n].2).collect(),
            assets: tilesets.iter().map(|(asset, ..)| *asset).collect(),
            menu: Vec::new(),
        }
    }

    /// The budget panel's lines: those of the view shown.
    fn budget(budget: &BudgetUi) -> Self {
        Self {
            items: budget.lines(),
            ..Self::default()
        }
    }

    /// The menu's lines at `level`.
    fn menu(menu: Vec<offscreen::MenuSection>, level: Level) -> Self {
        Self {
            items: menu::items(&menu, level),
            marked: menu::marked(&menu, level),
            assets: Vec::new(),
            menu,
        }
    }

    /// Lines of text in `cols` columns.
    fn text(text: &str, cols: u16) -> Self {
        let lines = chrome::wrap(text, usize::from(cols.max(3)) - 2);
        Self {
            items: lines.into_iter().map(|l| (l, String::new())).collect(),
            ..Self::default()
        }
    }

    /// The link typed so far, its end in view; what Enter alone does while
    /// there is none.
    fn paste(typed: &str, copied: Option<&str>, cols: u16) -> Self {
        let said = match (typed.is_empty(), copied) {
            (true, None) => "tuile://goto?...".to_owned(),
            (true, Some(_)) => "Enter alone: the link copied here".to_owned(),
            (false, _) => {
                let room = usize::from(cols.max(4)) - 3;
                let skip = typed.chars().count().saturating_sub(room);
                typed.chars().skip(skip).collect::<String>() + "_"
            }
        };
        Self {
            items: vec![(said, String::new())],
            ..Self::default()
        }
    }

    fn of(panel: Panel, viewer: &OffscreenViewer) -> Self {
        match panel {
            Panel::Budget | Panel::Link | Panel::Paste => Self::default(),
            Panel::Menu(level) => Self::menu(viewer.menu(), level),
            Panel::Layers => Self {
                items: viewer.layers(),
                marked: vec![viewer.layer()],
                ..Self::default()
            },
            Panel::Tilesets => Self::tilesets(&viewer.tilesets()),
        }
    }
}

impl Ui {
    /// The layout for the terminal as it is now.
    fn place(&mut self, measured: &Measured<'_>, size: TerminalSize) {
        let wanted = match self.panel {
            Some(Panel::Budget) => chrome::picker_rows(self.listing.items.len().min(BUDGET_ROWS)),
            // What an entry changes is in the picture: it keeps half.
            Some(Panel::Menu(_)) => {
                chrome::picker_rows(self.listing.items.len()).min((size.rows / 2).max(3))
            }
            Some(_) => chrome::picker_rows(self.listing.items.len()),
            None => 0,
        };
        self.placed = Placed::with_panel(
            measured.output,
            size,
            measured.options.max_size,
            self.asked,
            &self.credits,
            wanted,
        );
    }
}

fn take_gestures(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    measured: &Measured<'_>,
) -> anyhow::Result<Option<&'static str>> {
    let mut typed = false;
    while crossterm::event::poll(std::time::Duration::ZERO)? {
        let event = crossterm::event::read()?;
        // A pasted link comes as so many keys: they are the link's, and the
        // line is written once for all of them.
        if ui.panel == Some(Panel::Paste) && !ui.help {
            match typing(&event) {
                Typing::Not => {}
                Typing::Nothing => continue,
                Typing::Enter => {
                    go_to_the_typed(viewer, ui);
                    relayout(viewer, ui, stream, measured);
                    continue;
                }
                key => {
                    type_a_key(&mut ui.typed, key);
                    typed = true;
                    continue;
                }
            }
        }
        let Some(gesture) = gesture_in(&event, ui.panel.is_some()) else {
            continue;
        };
        // Esc leaves the help, then a panel, before it quits.
        if gesture == Gesture::Quit && is_escape(&event) && (ui.help || ui.panel.is_some()) {
            carry_out(viewer, ui, stream, Gesture::Back, measured);
            continue;
        }
        if gesture == Gesture::Quit {
            return Ok(Some("the person quit"));
        }
        carry_out(viewer, ui, stream, gesture, measured);
    }
    if typed && ui.panel == Some(Panel::Paste) {
        ui.listing = Listing::paste(&ui.typed, ui.copied.as_deref(), ui.placed.layout.cols);
        stream.show_panel(ui);
    }
    Ok(None)
}

/// What an event is to a link being typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typing {
    Char(char),
    Erase,
    Enter,
    /// A key the link has no use for: it does nothing.
    Nothing,
    /// Not the link's: Esc, Ctrl-C, the mouse, a resize.
    Not,
}

fn typing(event: &crossterm::event::Event) -> Typing {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    let Event::Key(key) = event else {
        return Typing::Not;
    };
    if key.kind == KeyEventKind::Release {
        return Typing::Nothing;
    }
    match key.code {
        KeyCode::Esc => Typing::Not,
        KeyCode::Char(_) if key.modifiers.contains(KeyModifiers::CONTROL) => Typing::Not,
        KeyCode::Char(c) => Typing::Char(c),
        KeyCode::Backspace => Typing::Erase,
        KeyCode::Enter => Typing::Enter,
        _ => Typing::Nothing,
    }
}

/// The most characters a link typed holds.
const LONGEST_LINK: usize = 4096;

fn type_a_key(typed: &mut String, key: Typing) {
    match key {
        Typing::Char(c) if typed.len() < LONGEST_LINK => typed.push(c),
        Typing::Erase => {
            typed.pop();
        }
        _ => {}
    }
}

/// Goes where the link typed says, or the last one copied here when none
/// was; the application says what is wrong with one that is no view's.
fn go_to_the_typed(viewer: &mut OffscreenViewer, ui: &mut Ui) {
    let typed = std::mem::take(&mut ui.typed);
    let link = if typed.trim().is_empty() {
        ui.copied.clone().unwrap_or_default()
    } else {
        typed
    };
    ui.panel = None;
    if let Err(why) = viewer.go_to_link(&link) {
        tracing::warn!("the link was not followed: {why}");
    }
}

fn is_escape(event: &crossterm::event::Event) -> bool {
    matches!(event, crossterm::event::Event::Key(k) if k.code == crossterm::event::KeyCode::Esc)
}

fn carry_out(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    gesture: Gesture,
    measured: &Measured<'_>,
) {
    // Under the help page the globe is not touched, but a button let go is
    // always let go.
    if ui.help
        && !matches!(
            gesture,
            Gesture::Help
                | Gesture::Back
                | Gesture::Stats
                | Gesture::Resize(..)
                | Gesture::Release(_)
        )
    {
        return;
    }
    stream.acted = true;
    let layout = ui.placed.layout;
    let at = |cell: (u16, u16)| layout.pixel_of(cell.0, cell.1);
    let centre = (
        f64::from(layout.frame.0) * 0.5,
        f64::from(layout.frame.1) * 0.5,
    );
    match gesture {
        Gesture::Press(button, cell) => viewer.press(button, at(cell)),
        Gesture::Release(button) => viewer.release(button),
        Gesture::MoveTo(cell) => viewer.move_to(at(cell)),
        Gesture::Wheel(lines, cell) => viewer.wheel(lines, cell.map_or(centre, at)),
        Gesture::Pan(x, y) => viewer.pan((x, y)),
        Gesture::Tilt(radians) => viewer.tilt(radians),
        Gesture::Turn(radians) => viewer.turn_heading(radians),
        Gesture::Key(key) => viewer.key(key),
        Gesture::Help => {
            ui.help = !ui.help;
            stream.show(ui, !ui.help);
        }
        Gesture::Back if ui.help => {
            ui.help = false;
            stream.show(ui, true);
        }
        Gesture::Back => {
            let left = ui.panel;
            ui.panel = left.and_then(Panel::back);
            open_listing(viewer, ui, measured);
            // The cursor on the section just left.
            if let Some(Panel::Menu(Level::Lines(section))) = left {
                ui.cursor = section;
            }
            relayout(viewer, ui, stream, measured);
        }
        Gesture::Budget if ui.panel == Some(Panel::Budget) => {
            // The panel's own key: the next view, and closed after the last.
            ui.budget.view += 1;
            if ui.budget.view >= ui.budget.views.len().max(1) {
                ui.panel = None;
            }
            open_listing(viewer, ui, measured);
            relayout(viewer, ui, stream, measured);
        }
        Gesture::Layers
        | Gesture::Tilesets
        | Gesture::Budget
        | Gesture::Menu
        | Gesture::NextPanel => {
            // The key of the panel open closes it; any other opens its own.
            let key_of = match gesture {
                Gesture::Layers => Some(Panel::Layers),
                Gesture::Tilesets => Some(Panel::Tilesets),
                Gesture::Budget => Some(Panel::Budget),
                Gesture::Menu => Some(Panel::Menu(Level::Sections)),
                _ => None,
            };
            ui.panel = match key_of {
                Some(Panel::Menu(_)) if matches!(ui.panel, Some(Panel::Menu(_))) => None,
                Some(panel) if ui.panel == Some(panel) => None,
                Some(panel) => Some(panel),
                None => Panel::next(ui.panel),
            };
            if ui.panel == Some(Panel::Budget) {
                ui.budget.start_again();
            }
            open_listing(viewer, ui, measured);
            relayout(viewer, ui, stream, measured);
        }
        Gesture::Panel(action) => {
            let before = (ui.panel, ui.listing.items.len());
            match ui.panel {
                Some(Panel::Menu(level)) => menu_key(viewer, ui, stream, level, action, measured),
                Some(panel) => panel_key(viewer, ui, panel, action),
                None => {}
            }
            // The rows alone while the picture keeps its place: over a slow
            // link, a cursor moved does not send the picture again.
            if before == (ui.panel, ui.listing.items.len()) {
                stream.show_panel(ui);
            } else {
                relayout(viewer, ui, stream, measured);
            }
        }
        Gesture::Capture => stream.capture(ui),
        Gesture::Sea => {
            if let Err(why) = viewer.switch_sea() {
                tracing::warn!("the sea was not switched: {why}");
            }
        }
        Gesture::Stats => {
            ui.asked = ui.asked.next();
            place(viewer, ui, measured);
            stream.show(ui, false);
        }
        Gesture::Resize(cols, rows) => {
            let size = TerminalSize {
                cols,
                rows,
                ..measure(measured.answers)
            };
            ui.place(measured, size);
            viewer.resize(ui.placed.layout.frame);
            stream.show(ui, false);
        }
        Gesture::Quit => {}
    }
}

/// What a key does in the menu: the cursor moves, a section opens, or an
/// entry is done — by the application, or here for what needs the terminal.
/// The panel stays, so that several can be set; its marks move when the
/// application has done it.
fn menu_key(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    level: Level,
    action: PanelAction,
    measured: &Measured<'_>,
) {
    let id = match moved(ui, action).map(|line| menu::picked(&ui.listing.menu, level, line)) {
        Some(menu::Picked::Open(section)) => {
            ui.panel = Some(Panel::Menu(Level::Lines(section)));
            open_listing(viewer, ui, measured);
            return;
        }
        Some(menu::Picked::Choose(id)) => id,
        Some(menu::Picked::Nothing) | None => return,
    };
    match viewer.choose(id) {
        Ok(Chosen::Done) => {}
        Ok(Chosen::Snapshot) => stream.capture(ui),
        Ok(Chosen::CopyLink) => copy_the_link(viewer.link(), ui, stream),
        Ok(Chosen::PasteLink) => {
            ui.typed.clear();
            ui.panel = Some(Panel::Paste);
            open_listing(viewer, ui, measured);
        }
        Ok(Chosen::Budget) => {
            ui.budget.start_again();
            ui.panel = Some(Panel::Budget);
            open_listing(viewer, ui, measured);
        }
        Err(why) => tracing::warn!("the menu's line was not done: {why}"),
    }
}

/// The link to the view on the person's clipboard, or printed where the
/// terminal is not known to have one to give.
fn copy_the_link(link: String, ui: &mut Ui, stream: &mut Stream) {
    ui.copied = Some(link.clone());
    if stream.clipboard {
        stream.copy(ui, link);
    } else {
        ui.panel = Some(Panel::Link);
        ui.listing = Listing::text(&link, ui.placed.layout.cols);
        ui.cursor = 0;
    }
}

/// Moves the cursor for `action`, or gives the line it applies.
fn moved(ui: &mut Ui, action: PanelAction) -> Option<usize> {
    let last = ui.listing.items.len().saturating_sub(1);
    match action {
        PanelAction::Up => ui.cursor = ui.cursor.saturating_sub(1),
        PanelAction::Down => ui.cursor = (ui.cursor + 1).min(last),
        PanelAction::Apply => return Some(ui.cursor),
        PanelAction::Pick(line) if line <= last => {
            ui.cursor = line;
            return Some(line);
        }
        PanelAction::Pick(_) => {}
    }
    None
}

/// What a key does in the budget panel: Up and Down scroll the lines, a
/// digit is a view.
fn budget_key(ui: &mut Ui, action: PanelAction) {
    let lines = ui.listing.items.len();
    let most = lines.saturating_sub(BUDGET_ROWS - 1);
    match action {
        PanelAction::Up => ui.cursor = ui.cursor.saturating_sub(1),
        PanelAction::Down => ui.cursor = (ui.cursor + 1).min(most),
        PanelAction::Pick(n) if n < ui.budget.views.len() => {
            ui.budget.view = n;
            ui.cursor = 0;
            ui.listing = Listing::budget(&ui.budget);
        }
        PanelAction::Pick(_) | PanelAction::Apply => {}
    }
}

/// The lines of the panel just opened (or changed): from the signals as
/// they are, the cursor on what it marks, or at the top of the budget's.
fn open_listing(viewer: &OffscreenViewer, ui: &mut Ui, measured: &Measured<'_>) {
    let Some(panel) = ui.panel else {
        return;
    };
    let cols = measure(measured.answers).cols;
    ui.cursor = 0;
    match panel {
        Panel::Budget => {
            ui.budget.drawn = None;
            ui.budget.refresh(viewer, cols, Instant::now());
            ui.listing = Listing::budget(&ui.budget);
        }
        Panel::Menu(level) => ui.listing = Listing::menu(viewer.menu(), level),
        Panel::Paste => ui.listing = Listing::paste(&ui.typed, ui.copied.as_deref(), cols),
        // Its text is the link it was opened with.
        Panel::Link => {}
        Panel::Layers | Panel::Tilesets => {
            ui.listing = Listing::of(panel, viewer);
            ui.cursor = ui.listing.marked.first().copied().unwrap_or(0);
        }
    }
}

/// What a key does in a panel: the cursor moves, or a line is applied. A
/// layer is chosen through the shared `imagery?name=` action and the panel
/// closes (the credits rows say whose pictures these now are); a tileset is
/// switched through the shared `tileset?asset=&show=` action and the panel
/// stays, its mark moving when the session has done it.
fn panel_key(viewer: &mut OffscreenViewer, ui: &mut Ui, panel: Panel, action: PanelAction) {
    if panel == Panel::Budget {
        budget_key(ui, action);
        return;
    }
    let Some(index) = moved(ui, action) else {
        return;
    };
    match panel {
        Panel::Budget | Panel::Menu(_) | Panel::Link | Panel::Paste => {}
        Panel::Layers => match viewer.use_layer(index) {
            Ok(()) => ui.panel = None,
            Err(why) => tracing::warn!("the layer was not changed: {why}"),
        },
        Panel::Tilesets => {
            let Some(&asset) = ui.listing.assets.get(index) else {
                return;
            };
            let on = !ui.listing.marked.contains(&index);
            if let Err(why) = viewer.switch_tileset(asset, on) {
                tracing::warn!("the tileset was not switched: {why}");
            }
        }
    }
}

/// The layout again, for a panel opened or closed: the engine's frame is
/// resized when the picture's size changed, and the screen is shown at once
/// (the last frame rescaled until the engine's own arrives).
fn relayout(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    measured: &Measured<'_>,
) {
    let before = ui.placed.layout.frame;
    ui.place(measured, measure(measured.answers));
    if ui.placed.layout.frame != before {
        viewer.resize(ui.placed.layout.frame);
    }
    stream.show(ui, false);
}

/// What the panel marks, when it shows it: a layer chosen by a link or the
/// `i` key, a tileset switched by a link, moves the mark.
fn refresh_panel(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    measured: &Measured<'_>,
) {
    let Some(panel) = ui.panel else {
        return;
    };
    if panel == Panel::Budget {
        return refresh_budget(viewer, ui, stream, measured);
    }
    if matches!(panel, Panel::Link | Panel::Paste) {
        return;
    }
    let now = Listing::of(panel, viewer);
    if now == ui.listing {
        return;
    }
    // The scene's clock alone, at an hour a second, is not written faster
    // than the budget is.
    let marks_moved = now.marked != ui.listing.marked;
    if !marks_moved
        && stream
            .panel_at
            .is_some_and(|at| at.elapsed() < BUDGET_EVERY)
    {
        return;
    }
    ui.listing = now;
    stream.show_panel(ui);
}

/// The budget panel, when the published signals moved: its rows written
/// again, alone — the picture is not sent again for them — in one
/// synchronized update; the layout again only when the view's length
/// changed.
fn refresh_budget(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    measured: &Measured<'_>,
) {
    let started = Instant::now();
    if !ui.budget.refresh(viewer, ui.placed.layout.cols, started) {
        return;
    }
    let rows = ui.listing.items.len().min(BUDGET_ROWS);
    ui.listing = Listing::budget(&ui.budget);
    ui.cursor = ui
        .cursor
        .min(ui.listing.items.len().saturating_sub(BUDGET_ROWS - 1));
    if ui.listing.items.len().min(BUDGET_ROWS) != rows {
        relayout(viewer, ui, stream, measured);
    } else {
        stream.show_panel(ui);
    }
    ui.budget.spent += started.elapsed();
}

/// The layout for the stats now asked, on the terminal as it is.
fn place(viewer: &mut OffscreenViewer, ui: &mut Ui, measured: &Measured<'_>) {
    let size = measure(measured.answers);
    ui.place(measured, size);
    viewer.resize(ui.placed.layout.frame);
}

/// The credits as the application says them now; when they changed, they
/// are laid out again (the picture gives or takes a row) and drawn at once.
fn refresh_credits(
    viewer: &mut OffscreenViewer,
    ui: &mut Ui,
    stream: &mut Stream,
    measured: &Measured<'_>,
) -> anyhow::Result<()> {
    let credits = viewer.credits();
    if credits == ui.credits {
        return Ok(());
    }
    ui.credits = credits;
    let before = ui.placed.layout.frame;
    ui.place(measured, measure(measured.answers));
    if ui.placed.layout.frame != before {
        viewer.resize(ui.placed.layout.frame);
    }
    stream.show(ui, false);
    Ok(())
}

/// What the status line says of the sea, when it changed: switched by the
/// key or a link, or found to have no water to be drawn on.
fn refresh_sea(viewer: &OffscreenViewer, ui: &mut Ui, stream: &mut Stream) {
    let sea = viewer.sea();
    if sea != ui.sea {
        ui.sea = sea;
        stream.show(ui, false);
    }
}

/// The sea in the status line.
fn sea_text(sea: SeaShown) -> &'static str {
    match sea {
        SeaShown::Off => "sea off",
        SeaShown::On => "sea on",
        SeaShown::NoWaterMask => "sea on, but this terrain has no water mask",
    }
}

/// The action a link names, for a message or the log: never its query.
fn link_action(link: &str) -> String {
    let rest = link.split_once(':').map_or(link, |(_, rest)| rest);
    let rest = rest.trim_start_matches('/');
    rest.split(['?', '/']).next().unwrap_or("").to_owned()
}

/// Frames on their way to the terminal: handed to the writer thread, which
/// encodes and writes them, and counted when it reports them back.
struct Stream {
    writer: Writer,
    output: Output,
    pace: Pace,
    /// Where each frame's time went, over the last frames.
    stats: Stats,
    /// When the last frame was handed over (the session's start before any).
    last_handoff: Instant,
    /// When the last frame's write ended.
    last_end: Option<Instant>,
    /// What the engine has spent since the last frame, turn by turn.
    gap: EngineSplit,
    /// Frame buffers the writer gave back.
    spare: Vec<Vec<u8>>,
    adapter: String,
    captures: Captures,
    /// The last thing the application said, as last read.
    heard: Option<String>,
    /// Whether the terminal takes a link on its clipboard.
    clipboard: bool,
    /// When the panel's rows were last written alone.
    panel_at: Option<Instant>,
    /// The person did something since the last turn.
    acted: bool,
}

/// The frames saved as PNGs: where, how many, and what the status line says
/// of the last for a few seconds.
struct Captures {
    dir: PathBuf,
    taken: u32,
    notice: Option<(String, Instant)>,
}

/// How long the status line keeps saying where a capture went.
const NOTICE_FOR: Duration = Duration::from_secs(8);

impl Captures {
    fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir: dir
                .or_else(offscreen::captures_folder)
                .unwrap_or_else(std::env::temp_dir),
            taken: 0,
            notice: None,
        }
    }

    /// The next file: the second it is asked at, and a number for those of
    /// one second.
    fn next_path(&mut self) -> PathBuf {
        self.taken += 1;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.dir.join(format!("tuile-{secs}-{}.png", self.taken))
    }
}

impl Stream {
    /// Whether the next turn is held back until the terminal has taken the
    /// frame that waits (`waves_wait`): with `only_waves`, all that would be
    /// drawn is the waves a moment on.
    fn holds_the_waves(&self, only_waves: bool) -> bool {
        waves_wait(only_waves, self.acted, self.writer.waiting())
    }

    /// The status line's text.
    fn status_text(&self, sea: SeaShown, budget: Option<&str>) -> String {
        if let Some((notice, at)) = &self.captures.notice {
            if at.elapsed() < NOTICE_FOR {
                return notice.clone();
            }
        }
        if let Some(line) = budget {
            return line.to_owned();
        }
        // The keys first: a telephone's line ends soon after them.
        format!(
            "o options · ? help · q quits · {} · {} · {}",
            sea_text(sea),
            self.output.name(),
            self.stats.status()
        )
    }

    /// The report the full status shows; nothing otherwise.
    fn report(&self, ui: &Ui) -> String {
        match ui.placed.stats {
            StatsMode::Full => self.stats.report(),
            _ => String::new(),
        }
    }

    /// A job with the screen as `ui` says it, and no frame.
    fn job(&self, ui: &Ui, help_was_up: bool) -> Job {
        Job {
            rgba: None,
            size: (0, 0),
            placed: ui.placed,
            credits: ui.credits.clone(),
            picker: ui.panel.map(|panel| Picked {
                title: panel.title(ui),
                items: ui.listing.items.clone(),
                marked: ui.listing.marked.clone(),
                cursor: ui.cursor,
                numbered: panel.numbered(),
            }),
            status: self.status_text(ui.sea, ui.budget_line.as_deref()),
            report: self.report(ui),
            help: ui.help,
            help_was_up,
            redraw: false,
            panel_only: false,
            capture: None,
            copy: None,
            engine: std::time::Duration::ZERO,
            split: EngineSplit::default(),
            handed: Instant::now(),
        }
    }

    /// Asks the writer to save the frame it holds as a PNG: the engine's
    /// pixels at their own size. What came of it is read by [`Self::noted`].
    fn capture(&mut self, ui: &Ui) {
        let path = self.captures.next_path();
        let job = Job {
            capture: Some(path),
            ..self.job(ui, false)
        };
        self.hand_over(job);
    }

    /// Puts `link` on the person's clipboard, by the terminal.
    fn copy(&mut self, ui: &Ui, link: String) {
        self.notice("link sent to the clipboard".to_owned());
        let job = Job {
            copy: Some(link),
            redraw: true,
            ..self.job(ui, false)
        };
        self.hand_over(job);
    }

    /// Says `line` on the status line for a few seconds.
    fn notice(&mut self, line: String) {
        self.captures.notice = Some((line, Instant::now()));
    }

    /// What the application says to the person, when it is something new: a
    /// link that is no view's, a recording's file, a terrain without water.
    fn hear(&mut self, said: Option<&str>, ui: &Ui) {
        if said == self.heard.as_deref() {
            return;
        }
        self.heard = said.map(str::to_owned);
        if let Some(said) = said {
            self.notice(said.to_owned());
            self.show(ui, false);
        }
    }

    /// The captures the writer has saved or failed, said on the status line
    /// at once.
    fn noted(&mut self, ui: &Ui) {
        let outcomes = self.writer.captured();
        if outcomes.is_empty() {
            return;
        }
        for outcome in outcomes {
            let line = match outcome {
                Ok(path) => format!("saved {}", path.display()),
                Err(why) => format!("capture failed: {why}"),
            };
            tracing::info!("{line}");
            self.notice(line);
        }
        self.show(ui, false);
    }

    /// The panel's rows alone, written again on the writer thread: one
    /// synchronized update with nothing of the picture in it.
    fn show_panel(&mut self, ui: &Ui) {
        if ui.panel.is_none() || ui.help {
            return;
        }
        self.panel_at = Some(Instant::now());
        let job = Job {
            redraw: true,
            panel_only: true,
            ..self.job(ui, false)
        };
        self.hand_over(job);
    }

    /// The screen as `ui` says it, at once: the rows under the picture
    /// erased and drawn again, the help page if it is up, else the last
    /// frame written again (rescaled when the picture's size changed, until
    /// the engine's next one arrives). One synchronized update, on the
    /// writer thread, which owns the last frame.
    fn show(&mut self, ui: &Ui, help_was_up: bool) {
        let job = Job {
            redraw: true,
            ..self.job(ui, help_was_up)
        };
        self.hand_over(job);
    }

    /// Hands a finished frame to the writer: never waits for the terminal.
    /// Under the help page the frame is only kept, to be drawn when the page
    /// goes.
    fn send(&mut self, picture: offscreen::Picture<'_>, ui: &Ui) {
        let ready = Instant::now();
        let mut rgba = self.spare.pop().unwrap_or_default();
        opaque(picture.pixels, &mut rgba);
        let mut job = self.job(ui, false);
        job.rgba = Some(rgba);
        job.size = picture.size;
        if !ui.help {
            self.gap.add_turn(picture.split);
            // The picture was ready when this call began.
            job.engine = ready.saturating_duration_since(self.last_handoff);
            job.split = std::mem::take(&mut self.gap);
        }
        job.handed = Instant::now();
        self.last_handoff = job.handed;
        self.pace.note(job.handed);
        self.hand_over(job);
    }

    fn hand_over(&mut self, job: Job) {
        if let Some(buffer) = self.writer.hand_over(job) {
            self.stats.dropped += 1;
            self.keep(buffer);
        }
    }

    fn keep(&mut self, buffer: Vec<u8>) {
        if self.spare.len() < 3 {
            self.spare.push(buffer);
        }
    }

    /// Takes in what the writer has finished; its failure is the session's.
    fn collect(&mut self) -> anyhow::Result<()> {
        let done = self.writer.written().map_err(anyhow::Error::msg)?;
        self.note(done);
        Ok(())
    }

    fn note(&mut self, done: Vec<Done>) {
        for frame in done {
            let interval = self
                .last_end
                .map(|end| frame.ended.saturating_duration_since(end));
            self.last_end = Some(frame.ended);
            self.stats.note(FrameTimes {
                engine: frame.engine,
                encode: frame.encode,
                compress: frame.compress,
                base64: frame.base64,
                write: frame.write,
                queued: frame.queued,
                bytes: frame.bytes,
                size: frame.size,
                interval,
                split: frame.split,
            });
            self.keep(frame.buffer);
        }
    }

    /// Ends the writer after the job it holds.
    fn finish(&mut self) -> anyhow::Result<()> {
        let done = self.writer.finish().map_err(anyhow::Error::msg)?;
        self.note(done);
        Ok(())
    }
}

/// `pixels` with every alpha full: the terminal composites nothing.
fn opaque(pixels: &[u8], into: &mut Vec<u8>) {
    into.clear();
    into.extend_from_slice(pixels);
    for alpha in into.iter_mut().skip(3).step_by(4) {
        *alpha = u8::MAX;
    }
}

/// Writes a status line on its own, outside a frame.
fn status(out: &mut impl std::io::Write, placed: &Placed, text: &str) -> std::io::Result<()> {
    let mut bytes = Vec::new();
    chrome::draw_status(&mut bytes, placed, text, "");
    out.write_all(&bytes)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::Output;
    use crate::stats::FrameTimes;

    fn stream() -> Stream {
        stream_to(Vec::new())
    }

    fn stream_to(out: impl std::io::Write + Send + 'static) -> Stream {
        Stream {
            writer: Writer::spawn(Encoder::new(Output::ApcGraphics), out, None).expect("thread"),
            output: Output::ApcGraphics,
            pace: Pace::new(None),
            stats: Stats::default(),
            last_handoff: Instant::now(),
            last_end: None,
            gap: EngineSplit::default(),
            spare: Vec::new(),
            adapter: "a test adapter".to_owned(),
            captures: Captures::new(None),
            heard: None,
            clipboard: false,
            panel_at: None,
            acted: false,
        }
    }

    /// A terminal at the end of a slow link: each write takes its time.
    struct SlowLink(Duration);

    impl std::io::Write for SlowLink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            std::thread::sleep(self.0);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn ui() -> Ui {
        let size = TerminalSize {
            cols: 12,
            rows: 8,
            pixels: None,
        };
        Ui {
            asked: StatsMode::Compact,
            help: false,
            placed: Placed::new(Output::ApcGraphics, size, None, StatsMode::Compact),
            credits: String::new(),
            sea: SeaShown::On,
            panel: None,
            listing: Listing::default(),
            budget: BudgetUi::default(),
            cursor: 0,
            typed: String::new(),
            copied: None,
            budget_line: None,
        }
    }

    /// One frame of the loop's, as `run` hands it over.
    fn hand_a_frame(stream: &mut Stream, ui: &Ui) {
        let job = Job {
            rgba: Some(vec![9; 4 * 4 * 4]),
            size: (4, 4),
            ..stream.job(ui, false)
        };
        stream.pace.note(Instant::now());
        stream.hand_over(job);
    }

    /// **A sea in view is sent as fast as the link takes it, and no faster**:
    /// over half a second of waves to a slow terminal, no frame is drawn to
    /// be thrown away, none piles up, and the frames keep coming.
    #[test]
    fn waves_go_at_the_links_pace_and_never_queue() {
        let mut stream = stream_to(SlowLink(Duration::from_millis(30)));
        let ui = ui();
        let end = Instant::now() + Duration::from_millis(600);
        let mut drawn = 0u64;
        while Instant::now() < end {
            if !stream.holds_the_waves(true) {
                hand_a_frame(&mut stream, &ui);
                drawn += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(stream.stats.dropped, 0, "{drawn} drawn");
        assert!(drawn >= 3, "the waves keep coming: {drawn}");
        stream.finish().expect("the writer ends");
        assert_eq!(stream.stats.frames, drawn, "each one was shown");
        // A gesture does not wait for the link: the newest frame wins.
        let mut stream = stream_to(SlowLink(Duration::from_millis(200)));
        hand_a_frame(&mut stream, &ui);
        while stream.writer.waiting() {
            std::thread::sleep(Duration::from_millis(1));
        }
        hand_a_frame(&mut stream, &ui);
        assert!(stream.holds_the_waves(true));
        stream.acted = true;
        assert!(!stream.holds_the_waves(true));
    }

    /// `--max-fps` holds the waves as it holds everything: a frame is due
    /// only once the cap's interval has passed.
    #[test]
    fn waves_keep_to_the_frame_rate_asked() {
        let mut stream = stream();
        stream.pace = Pace::new(Some(20.0));
        let ui = ui();
        let end = Instant::now() + Duration::from_millis(500);
        let mut drawn = 0;
        while Instant::now() < end {
            if !stream.holds_the_waves(true) && stream.pace.due(Instant::now()) {
                hand_a_frame(&mut stream, &ui);
                drawn += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!((2..=11).contains(&drawn), "{drawn} frames in half a second");
    }

    fn key(code: crossterm::event::KeyCode) -> crossterm::event::Event {
        use crossterm::event::{Event, KeyEvent, KeyModifiers};
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn a_menu() -> Vec<offscreen::MenuSection> {
        use tuile_viewer::offscreen::{default_menu, ImageryChoice, TilesetChoice};
        let layers = [ImageryChoice::new("one", "One", 1, "")];
        default_menu(&layers, &[TilesetChoice::new("Mesh", 7)], &[])
    }

    /// **Every entry of the menu is reached with the arrows and Enter**, and
    /// Esc leads back to the sections, then out.
    #[test]
    fn arrows_enter_and_esc_reach_every_entry() {
        use crossterm::event::KeyCode;
        let menu = a_menu();
        let mut ui = ui();
        // Down `n` times, then Enter: the line applied.
        let walk = |ui: &mut Ui, n: usize| {
            ui.cursor = 0;
            let mut applied = None;
            for code in std::iter::repeat_n(KeyCode::Down, n).chain([KeyCode::Enter]) {
                match gesture_in(&key(code), true) {
                    Some(Gesture::Panel(action)) => applied = moved(ui, action),
                    other => panic!("{code:?} is not the panel's: {other:?}"),
                }
            }
            applied
        };
        for (n, section) in menu.iter().enumerate() {
            ui.listing = Listing::menu(menu.clone(), Level::Sections);
            let line = walk(&mut ui, n).expect("a section");
            let opened = menu::picked(&menu, Level::Sections, line);
            assert_eq!(opened, menu::Picked::Open(n));
            let level = Level::Lines(n);
            for (m, entry) in section.lines.iter().enumerate() {
                ui.listing = Listing::menu(menu.clone(), level);
                let line = walk(&mut ui, m).expect("a line");
                let id = entry.id.expect("an entry");
                assert_eq!(menu::picked(&menu, level, line), menu::Picked::Choose(id));
            }
            let back = Panel::Menu(level).back();
            assert_eq!(back, Some(Panel::Menu(Level::Sections)));
        }
        assert_eq!(Panel::Menu(Level::Sections).back(), None);
        assert_eq!(Panel::Layers.back(), None, "Esc closes the other panels");
    }

    /// A pasted link is typed whole, letters that are keys elsewhere
    /// included; Esc and Ctrl-C keep their meaning.
    #[test]
    fn a_pasted_link_is_text_and_not_keys() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let link = "tuile://goto?lon=6.8&lat=45.8&altitude=12000";
        let mut typed = String::new();
        for c in link.chars() {
            type_a_key(&mut typed, typing(&key(KeyCode::Char(c))));
        }
        assert_eq!(typed, link);
        type_a_key(&mut typed, typing(&key(KeyCode::Backspace)));
        assert_eq!(typed, link[..link.len() - 1]);
        assert_eq!(typing(&key(KeyCode::Enter)), Typing::Enter);
        assert_eq!(typing(&key(KeyCode::Esc)), Typing::Not);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(typing(&Event::Key(ctrl_c)), Typing::Not);
        let shown = Listing::paste(&typed, None, 40).items.remove(0).0;
        assert!(
            shown.ends_with("altitude=1200_"),
            "its end in view: {shown}"
        );
        assert!(shown.chars().count() < 40);
    }

    /// A link is sent to a terminal known to take it, and printed whole in
    /// the panel on any other.
    #[test]
    fn a_link_is_copied_or_printed() {
        let link = "tuile://goto?lon=6.8650000&lat=45.8326000&altitude=12000.0";
        let (mut stream, mut shown) = (stream(), ui());
        copy_the_link(link.to_owned(), &mut shown, &mut stream);
        assert_eq!(shown.panel, Some(Panel::Link));
        let printed: String = shown
            .listing
            .items
            .iter()
            .map(|(l, _)| l.as_str())
            .collect();
        assert_eq!(printed, link);
        let (mut stream, mut copied) = (super::tests::stream_to(Vec::new()), ui());
        stream.clipboard = true;
        copy_the_link(link.to_owned(), &mut copied, &mut stream);
        assert_eq!(copied.panel, None, "nothing to print");
        assert_eq!(copied.copied.as_deref(), Some(link));
        assert!(stream.status_text(SeaShown::On, None).contains("clipboard"));
    }

    /// The status line leads with the keys, within a telephone's 40
    /// columns; it gives way to what the application says, once.
    #[test]
    fn the_status_line_leads_with_the_keys_and_says_what_is_said() {
        let mut stream = stream();
        let line: String = stream
            .status_text(SeaShown::Off, None)
            .chars()
            .take(39)
            .collect();
        assert!(
            line.contains("o options") && line.contains("q quits"),
            "{line}"
        );
        assert_eq!(stream.status_text(SeaShown::Off, Some("budget")), "budget");
        stream.hear(Some("recording to a file"), &ui());
        assert_eq!(
            stream.status_text(SeaShown::Off, None),
            "recording to a file"
        );
        stream.captures.notice = None;
        stream.hear(Some("recording to a file"), &ui());
        assert_eq!(stream.captures.notice, None, "said once");
    }

    /// The status line says whether the sea is on, and why there is none.
    #[test]
    fn the_status_line_says_the_state_of_the_sea() {
        let stream = stream();
        assert!(stream.status_text(SeaShown::Off, None).contains("sea off"));
        assert!(stream.status_text(SeaShown::On, None).contains("sea on ·"));
        let none = stream.status_text(SeaShown::NoWaterMask, None);
        assert!(none.contains("no water mask"), "{none}");
    }

    /// No frame, no report; with frames, the output, the adapter and a line
    /// for every stage: what `run` writes to stderr once the terminal is
    /// back.
    #[test]
    fn the_exit_report_names_the_output_and_the_stages() {
        let mut stream = stream();
        assert_eq!(exit_report(&stream, StatsMode::Compact), None);
        stream.stats.note(FrameTimes {
            size: (640, 480),
            ..FrameTimes::default()
        });
        assert_eq!(
            exit_report(&stream, StatsMode::Off),
            None,
            "--stats off asks for no figures"
        );
        let report = exit_report(&stream, StatsMode::Compact).expect("a report");
        assert!(
            report.starts_with("APC graphics on a test adapter: "),
            "{report}"
        );
        assert!(report.contains("write blocked") && report.contains("640x480"));
        assert!(
            report.contains("tile resolve") && report.contains("pass + submit"),
            "the draw's stages are in the exit report: {report}"
        );
    }

    /// The tilesets on are the marked lines, each with its asset; a host
    /// that offers none still has a line saying so, with nothing to switch.
    #[test]
    fn the_tilesets_panel_marks_those_on() {
        let listing = Listing::tilesets(&[
            (7, "Mesh".to_owned(), true),
            (8, "City".to_owned(), false),
            (9, "Coast".to_owned(), true),
        ]);
        assert_eq!(listing.marked, [0, 2]);
        assert_eq!(listing.assets, [7, 8, 9]);
        assert_eq!(listing.items[1], ("City".to_owned(), "asset 8".to_owned()));
        let none = Listing::tilesets(&[]);
        assert_eq!(none.items.len(), 1);
        assert!(none.assets.is_empty() && none.marked.is_empty());
    }
}
