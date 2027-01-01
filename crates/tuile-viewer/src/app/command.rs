// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Carrying out a [`Command`], whoever gave it.
//!
//! The keys, the steering URLs and a script's commands all end here, so there is one place where
//! "north up" or "freeze" is done and no way for the two to drift apart. URLs
//! arrive on a queue filled by the desktop's event dispatch and are drained by
//! the loop: the camera is only ever moved from the thread that draws it.

use super::{App, DIAGNOSTICS};
use crate::snapshot::Snapshot;
use crate::steer::{self, Command, Request};

impl App {
    /// Drains what arrived from outside since the last turn of the loop.
    ///
    /// A URL that is not a command is dropped with one line and nothing else:
    /// it comes from outside the process, and must not be able to do more than
    /// fail.
    pub(super) fn take_the_commands(&mut self) {
        #[cfg(target_os = "android")]
        super::importing::take_from_the_activity();
        while let Ok(request) = self.requests.try_recv() {
            // A configuration file, or an import link: see `importing`.
            #[cfg(not(target_arch = "wasm32"))]
            if self.take_an_import(&request) {
                continue;
            }
            match request {
                // A script's command arrives already read and already checked.
                Request::Do(command) => self.apply(command),
                // A script named a layer; which one is the host's list to say.
                Request::Imagery(name) => match steer::layer_named(self.imagery.layers, &name) {
                    Ok(layer) => self.apply(Command::Imagery(layer)),
                    Err(why) => tracing::error!("script ignored: {why}"),
                },
                Request::Url(url) => match steer::parse_url_among(&url, self.imagery.layers) {
                    Ok(commands) => commands.into_iter().for_each(|c| self.apply(c)),
                    Err(why) => tracing::error!("steering URL ignored: {why}"),
                },
                Request::Pasted(text) => self.go_to_the_link(text),
                Request::Note(text) => self.note_on_the_tape(&text),
                #[cfg(target_arch = "wasm32")]
                Request::RecordBound(bytes) => self.bound_the_recording(bytes),
                // Taken above; a page has no files to import.
                Request::Import { .. } | Request::ImportFile(_) | Request::ImportFailed(_) => {}
            }
        }
    }

    /// A steering URL from inside the process — a steering script's — read
    /// as one from outside is.
    pub(super) fn queue_url(&mut self, url: String) {
        match steer::parse_url_among(&url, self.imagery.layers) {
            Ok(commands) => commands.into_iter().for_each(|c| self.apply(c)),
            Err(why) => tracing::error!("steering URL ignored: {why}"),
        }
    }

    /// The link that brings a viewer back to this view and this moment: what
    /// `C` copies and a script's `view url` reads.
    #[cfg(feature = "offscreen")]
    pub(crate) fn link_to_this_view(&self) -> String {
        steer::link_at(
            &steer::view_of(self.controller.target()),
            &self.clock_state(),
        )
    }

    /// The last thing said, while the title bar would show it.
    #[cfg(feature = "offscreen")]
    pub(crate) fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|(text, _)| text.as_str())
    }

    /// The budget's line, while it is asked for: what the credits bar leads
    /// with in a window.
    #[cfg(feature = "offscreen")]
    pub(crate) fn budget_line_text(&self) -> Option<String> {
        self.views
            .budget_line
            .then(|| super::credits::budget_line(tuile_core::metrics::budget().as_ref()))
    }

    /// Whose pictures these are, as one line of text: the imagery layer's
    /// name and attribution (what the window's title bar and a phone's
    /// caption say), then the credits of the 3D Tiles drawn (what the
    /// credits bar says). The terminal shows it as text.
    #[cfg(feature = "offscreen")]
    pub(crate) fn credits_text(&self) -> String {
        let imagery = crate::snapshot::current()
            .and_then(|snapshot| snapshot.imagery)
            .map(|layer| format!("{} · {}", layer.name, layer.attribution));
        let surfaces = self.surface_credits().filter(|text| !text.is_empty());
        [imagery, surfaces]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" — ")
    }

    /// Whether a session without a window can carry out `url`: it is read as
    /// any steering URL is, and what needs a window or a position service
    /// is refused by name, so that it is never dropped without a word.
    #[cfg(feature = "offscreen")]
    pub(crate) fn check_link(&self, url: &str) -> Result<(), String> {
        let commands =
            steer::parse_url_among(url, self.imagery.layers).map_err(|why| why.to_string())?;
        for command in &commands {
            let name = match command {
                Command::Here => "here (there is no position service here)",
                Command::Snapshot => "snapshot (there is no shutter here)",
                _ => continue,
            };
            return Err(format!("the action {name} is not done off screen yet"));
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, command: Command) {
        // Whatever it changes is seen at once, not on the next wake-up.
        self.demand.poke();
        match command {
            Command::Goto(goto) => {
                // Where it leads, before the eye leaves: a sunset in the
                // link is the one there.
                let to = steer::destination(&self.controller, goto);
                if let Some(time) = goto.time {
                    self.retime(time, &to);
                }
                if !goto.says_where() {
                    return;
                }
                match goto.seconds.filter(|s| *s > 0.0) {
                    Some(seconds) => {
                        let from = steer::view_of(self.controller.target());
                        self.flight = Some(super::flight::Flight::new(
                            from,
                            to,
                            web_time::Instant::now(),
                            seconds,
                        ));
                    }
                    None => {
                        self.flight = None;
                        steer::go(&mut self.controller, goto);
                    }
                }
                // A place somebody named is not a secret.
                self.located = false;
            }
            Command::NorthUp => {
                let viewport = self.viewport();
                steer::north_up(&mut self.controller, viewport);
            }
            Command::Here => self.locator.request(
                web_time::Instant::now(),
                crate::location::Placement::OVERHEAD,
            ),
            Command::Tileset { asset, on } => self.switch_tileset(asset, on),
            Command::Freeze(on) => {
                self.views.freeze = on;
                tracing::info!("traversal freeze: {on}");
            }
            Command::Wireframe(on) => self.views.wireframe = on,
            Command::TileLabels(on) => self.tile_labels.forced = on,
            Command::Budget(ask) => {
                // The viewer's ordinary navigation runs the interactive
                // specification: that is its context. An override is a
                // diagnostic, said so in the log and on the line.
                let (query, overridden) = ask.query(tuile_core::budget::SpecKind::Interactive);
                tracing::info!(%query, overridden, "budget specification asked");
                self.budget_ask = ask;
                // The prediction follows the use context too.
                self.reconfigure_the_prediction();
                super::gestures::Carry::send(
                    self,
                    tuile_core::protocol::ClientMessage::Specify { query, overridden },
                );
            }
            Command::Predict(ask) => {
                self.predicting.ask = match ask {
                    Some(ask) => ask.over(&self.predicting.ask),
                    None => crate::steer::PredictAsk::default(),
                };
                self.reconfigure_the_prediction();
            }
            Command::BudgetLine(on) => self.views.budget_line = on,
            Command::BudgetWindow(ask) => self.ask_budget_window(ask),
            Command::Diagnostic(view) => {
                let view = view % DIAGNOSTICS.len();
                if self.views.diagnostic != view {
                    self.views.diagnostic = view;
                    let (name, reads) = DIAGNOSTICS[view];
                    tracing::info!("view: {name} — {reads}");
                }
            }
            Command::Lighting(lighting) => {
                if self.views.lighting != lighting {
                    self.views.lighting = lighting;
                    tracing::info!(lighting = lighting.name(), "lighting switched");
                }
                // Kept even when unchanged: a link that says what the
                // person already sees is still their choice.
                if self.keeps_choices {
                    crate::shell::keep_lighting(lighting);
                }
            }
            Command::Sea(sea) => self.switch_the_sea(sea),
            Command::Lens(lens) => {
                // A focal length *is* the field of view (L-1), so racking
                // the lens is one assignment and nothing else has to be
                // told: the frustum, the screen-space error and the
                // projection all follow `fovy`. `poke()` above has already
                // asked for the next frame, and `ViewSends::due` sees the
                // view differ from the last one sent, so the selection
                // takes the new demand that same frame — the coarse
                // ancestors a telephoto refines away from are the ones it
                // still has resident, so the frame is served by the chain
                // while the finer cut arrives (L-2, L-3).
                //
                // The mapping is the one thing that is *not* the field of
                // view (L-8), so it is kept beside the camera rather than
                // derived from it: `eye_views` builds every view through it,
                // and a change takes effect on the next selection with no
                // relaunch and nothing per-device.
                let was = (self.controller.target().fovy, self.views.projection);
                self.controller.set_fovy(lens.fovy());
                self.views.projection = lens.projection;
                if was != (self.controller.target().fovy, lens.projection) {
                    tracing::info!(lens = lens.name(), "lens racked");
                }
                // Kept even when unchanged: a link that says what the
                // person already sees is still their choice.
                if self.keeps_choices {
                    crate::shell::keep_lens(lens);
                }
            }
            Command::Surveys(ask) => self.ask_the_surveys(ask),
            Command::GroundMesh(simplify) => self.ask_the_ground_mesh(simplify),
            #[cfg(target_arch = "wasm32")]
            Command::Detail(times) => self.views.detail = super::input::detail_asked(times),
            #[cfg(target_arch = "wasm32")]
            Command::Margin(degrees) => {
                self.views.margin = if degrees.is_finite() {
                    degrees.clamp(0.0, 45.0).to_radians()
                } else {
                    0.0
                };
            }
            Command::CopyLink => self.copy_the_link(),
            Command::Snapshot => self.take_a_snapshot(),
            Command::PasteLink => self.go_to_the_copied_link(),
            // An application that is its own window was started with flags;
            // a page's viewer was started by its host's script, and has none.
            Command::ShowKeys if self.profile.owns_its_window => crate::desktop::alert(
                &format!("{} — keys and flags", self.title),
                &crate::start::usage(),
            ),
            Command::ShowKeys => crate::desktop::alert(
                &format!("{} — keys and gestures", self.title),
                &crate::start::keys(),
            ),
            Command::OpenConfiguration => crate::desktop::choose_configuration(),
            Command::Imagery(layer) => self.drape(layer),
            Command::Compression(choice) => self.compress(choice),
            Command::Clock { instant, rate } => {
                let wall = super::wall_seconds();
                self.atmosphere.clock.set(instant, wall);
                self.atmosphere.clock.set_rate(rate, wall);
                if rate != 0.0 {
                    self.resume_rate = rate;
                }
            }
            Command::Record(on) => self.record(on),
            Command::Metrics(on) => tuile_telemetry::set_metrics(on),
            Command::Profiling(on) => tuile_telemetry::set_profiling(on),
            Command::Fallback(rule) => {
                use tuile_core::budget::{FallbackRule, FallbackSpec, LayerId};
                self.fallback = Some(rule);
                let spec = rule.map_or_else(FallbackSpec::none, |(gap, hysteresis)| {
                    FallbackSpec::one(
                        FallbackRule::new(LayerId(0))
                            .with_gap(gap)
                            .with_hysteresis(hysteresis),
                    )
                });
                if let Some(session) = self.session.as_mut() {
                    let _ = tuile_core::protocol::GeometryStream::send(
                        &session.stream,
                        tuile_core::protocol::ClientMessage::Fallbacks(spec),
                    );
                }
            }
            Command::ClockNow => {
                self.atmosphere.clock.now(super::wall_seconds());
                self.resume_rate = 1.0;
                self.clock_event = None;
            }
            Command::NextImagery => {
                if let Some(next) = self.imagery.next() {
                    self.drape(next);
                }
            }
            Command::Scene(ask) => match self.scene_play.as_mut() {
                Some(play) => play.ask(ask, super::wall_seconds()),
                None => tracing::warn!("no scene is being played: scene ignored"),
            },
        }
    }

    /// Sets the scene's clock as a link says, for the view `to` it leads to.
    fn retime(&mut self, time: steer::Retime, to: &crate::start::StartView) {
        let wall = super::wall_seconds();
        self.atmosphere.clock = steer::retimed(self.atmosphere.clock, Some(time), to, wall);
        let rate = match time {
            steer::Retime::Start(settings) => {
                self.clock_event = settings.start.event();
                settings.rate
            }
            steer::Retime::Rate(rate) => rate,
        };
        if rate != 0.0 {
            self.resume_rate = rate;
        }
    }

    /// Puts the link to the present view on the clipboard: a bookmark to keep
    /// or to send, with the scene's clock. The person's own key press, so it
    /// is theirs to copy whatever the view shows.
    pub(super) fn copy_the_link(&mut self) {
        let link = steer::link_at(
            &steer::view_of(self.controller.target()),
            &self.clock_state(),
        );
        if crate::desktop::copy(&link) {
            self.say("link to this view copied");
        } else {
            self.say("no clipboard on this platform");
        }
    }

    /// Goes where the link on the clipboard says — a link `C` copied, here or
    /// in another session. Only a `goto`: what is pasted is a place, and a
    /// clipboard is not a way to flip switches.
    fn go_to_the_copied_link(&mut self) {
        match crate::desktop::paste() {
            crate::desktop::Pasted::Now(text) => self.go_to_the_link(text),
            // The text comes back on the queue: see `take_the_commands`.
            crate::desktop::Pasted::Later => {}
        }
    }

    /// Goes where `text`, from the clipboard, says — if it is a link to a
    /// view and nothing else.
    fn go_to_the_link(&mut self, text: Option<String>) {
        let goto = text
            .and_then(|text| steer::parse_url(text.trim()).ok())
            .and_then(|commands| match commands.as_slice() {
                [Command::Goto(goto)] => Some(*goto),
                _ => None,
            });
        match goto {
            Some(goto) => self.apply(Command::Goto(goto)),
            None => self.say("the clipboard holds no link to a view"),
        }
    }

    /// The clock as published: this frame's instant, its rate, and what a
    /// pause would run it at again.
    fn clock_state(&self) -> crate::menu::Clock {
        crate::menu::Clock {
            instant: self.instant,
            rate: self.atmosphere.clock.rate(),
            resume: self.resume_rate,
            event: self.clock_event,
        }
    }

    /// The state a key or a menu item is read against: the one last
    /// published, so that one press delivered twice asks for the same thing
    /// twice — see `crate::menu`.
    pub(crate) fn published(&self) -> crate::menu::State {
        let layers = self.imagery.layers.len();
        crate::snapshot::current().map_or(
            crate::menu::State {
                wireframe: self.views.wireframe,
                frozen: self.views.freeze,
                diagnostic: self.views.diagnostic,
                layer: self.imagery.layer,
                layers,
                lens: crate::lens::Lens::of_fovy(self.controller.target().fovy),
                clock: self.clock_state(),
                recording: self.is_recording(),
                tilesets: self.tilesets.bits(),
                metrics: tuile_telemetry::metrics_on(),
                profiling: tuile_telemetry::profiling_on(),
                budget_line: self.views.budget_line,
                budget_spec: self.budget_ask.kind,
                budget_window: self.panels[super::budget_screen::BOARD].window.shown(),
                budget_window_cumulative: self.panels[super::budget_screen::BOARD]
                    .window
                    .cumulative(),
                budget_window_tables: self.panels[super::budget_screen::BOARD].window.tables(),
                budget_window_issues: self.panels[super::budget_screen::BOARD]
                    .window
                    .issues_only(),
                budget_window_reservoir: self.panels[super::budget_screen::RESERVOIR]
                    .window
                    .shown(),
                compressed: self.imagery_compression != tuile_wgpu::ImageryCompression::Off,
                lit: self.views.lighting.is_on(),
                sea: self.views.sea,
                relief: self.surveys.chosen_at(),
                ground_mesh: self.ground_mesh,
            },
            |snapshot| crate::menu::State::of(&snapshot, layers),
        )
    }

    /// Publishes this frame's view for scripts, and keeps the title bar on it.
    ///
    /// `drawn` is the count of tiles in the frame just presented and whether
    /// all of them were the tiles selected; `None` on a turn of the loop that
    /// drew nothing, which leaves the last counts standing.
    pub(super) fn publish_the_view(&mut self, drawn: Option<(usize, bool)>) {
        if let Some(drawn) = drawn {
            self.drawn = drawn;
        }
        // The view's size, above the credits bar: what the centre is picked
        // in. The whole frame when there is no bar.
        let size = self.active.as_ref().map_or((0, 0), |_| {
            let (w, h) = self.viewport();
            (w as u32, h as u32)
        });
        let snapshot = Snapshot {
            wireframe: self.views.wireframe,
            frozen: self.views.freeze,
            located: self.located,
            tiles: self.drawn.0,
            settled: self.drawn.1,
            imagery: self.imagery.layers.get(self.imagery.layer),
            layer: self.imagery.layer,
            diagnostic: self.views.diagnostic,
            clock: self.clock_state(),
            recording: self.is_recording(),
            tilesets: self.tilesets.bits(),
            budget_line: self.views.budget_line,
            budget_spec: self.budget_ask.kind,
            budget_window: self.panels[super::budget_screen::BOARD].window.shown(),
            budget_window_cumulative: self.panels[super::budget_screen::BOARD].window.cumulative(),
            budget_window_tables: self.panels[super::budget_screen::BOARD].window.tables(),
            budget_window_issues: self.panels[super::budget_screen::BOARD]
                .window
                .issues_only(),
            budget_window_reservoir: self.panels[super::budget_screen::RESERVOIR].window.shown(),
            compression: self.imagery_compression,
            lighting: self.views.lighting,
            sea: self.views.sea,
            relief: self.surveys.chosen_at(),
            ground_mesh: self.ground_mesh,
            projection: self.views.projection,
            ..Snapshot::of(&self.controller, size)
        };
        crate::snapshot::publish(snapshot);
        if let Some(menu) = self.menu.as_mut() {
            menu.show(crate::menu::State::of(&snapshot, self.imagery.layers.len()));
        }
        self.keep_the_title(&snapshot);
    }

    /// The imagery on the GPU, by the format it is held in: `imagery BC7
    /// 31 MiB (360 × 88 KiB) · compression auto`, and the RGBA8 beside it
    /// where some had to stay RGBA8 — or still is, just after a switch.
    fn imagery_held(&self) -> Option<String> {
        let active = self.active.as_ref()?;
        let mut held = active.gpu.imagery.lock().ok()?.live_textures_by_format();
        // And the choice in force, which the menu switches: `compression
        // auto`, `compression off`.
        let line = format!(
            "{} · compression {}",
            held_line(active.gpu.imagery_plan().target, &mut held),
            super::compression::compression_name(self.imagery_compression)
        );
        // And, where the GPU encodes, what its encodes have done.
        let encodes = encode_line(
            active.gpu.imagery_encode_stats(),
            active.gpu.imagery_ns_per_block(),
            active.pump.last_uploads().deferred_encode,
        );
        Some(match encodes {
            Some(encodes) => format!("{line} · {encodes}"),
            None => line,
        })
    }

    /// The title bar: the application, where the eye is, and — for a few
    /// seconds — the last thing that was said.
    ///
    /// Rewritten a few times a second at most, and only when it changed: a
    /// title set every frame is sixty messages a second to the window server
    /// for a text nobody can read that fast.
    fn keep_the_title(&mut self, snapshot: &Snapshot) {
        /// How often the title may change while the eye moves.
        const EVERY: std::time::Duration = std::time::Duration::from_millis(250);
        /// How long a message stays beside the position.
        const NOTICE: std::time::Duration = std::time::Duration::from_secs(8);

        let now = web_time::Instant::now();
        if now.duration_since(self.title_at) < EVERY {
            return;
        }
        self.title_at = now;
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, since)| now.duration_since(*since) > NOTICE)
        {
            self.notice = None;
        }
        let mut title = format!(
            "{} — {} — {}",
            self.title,
            crate::snapshot::title(snapshot),
            clock_line(
                self.instant,
                self.atmosphere.clock.rate(),
                snapshot.view.lon.to_radians()
            )
        );
        // Whose pictures these are, for as long as they are on screen: the
        // title bar is the one piece of text this window has.
        if let Some(layer) = snapshot.imagery {
            title = format!("{title} — {} · {}", layer.name, layer.attribution);
        }
        // Whose 3D Tiles is not said here: the credits bar below the
        // picture says it, on every shell (see `credits`).
        // How the imagery is held, and what it holds: the one line that
        // tells a compressed session from an uncompressed one.
        let held = self.imagery_held();
        if let Some(held) = &held {
            title = format!("{title} — {held}");
        }
        if let Some((notice, _)) = &self.notice {
            title = format!("{title} — {notice}");
        }
        let waiting = self.waiting_note(now);
        if let Some(waiting) = &waiting {
            title = format!("{title} — {waiting}");
        }
        if title != self.title_shown {
            if let Some(active) = self.active.as_ref() {
                active.screen.set_title(&title);
            }
            // Where there is no title bar, the part a person needs: whose
            // pictures these are, and the last thing said.
            let mut caption = snapshot
                .imagery
                .map(|layer| format!("{} · {}", layer.name, layer.attribution))
                .unwrap_or_default();
            if let Some(held) = &held {
                caption = format!("{caption} — {held}");
            }
            if let Some((notice, _)) = &self.notice {
                caption = format!("{caption} — {notice}");
            }
            if let Some(waiting) = waiting {
                caption = format!("{caption} — {waiting}");
            }
            crate::desktop::caption(&caption);
            crate::desktop::view(snapshot);
            self.title_shown = title;
        }
    }
}

/// `imagery BC7 31 MiB (360 × 88 KiB)`: the plan's format first, then any
/// other the imagery is held in — each with its texture count and what one
/// texture holds on average, mip chain included, which is where a quarter
/// shows.
fn held_line(
    plan: tuile_core::texels::ImageryFormat,
    held: &mut [(tuile_core::texels::ImageryFormat, usize, usize)],
) -> String {
    held.sort_by_key(|(format, _, _)| *format != plan);
    let mib = |bytes: usize| bytes as f64 / f64::from(1u32 << 20);
    let mut parts: Vec<String> = held
        .iter()
        .map(|(format, bytes, count)| {
            format!(
                "{} {:.0} MiB ({count} × {:.0} KiB)",
                tuile_wgpu::format_name(*format),
                mib(*bytes),
                *bytes as f64 / 1024.0 / (*count).max(1) as f64
            )
        })
        .collect();
    if parts.is_empty() {
        parts.push(format!("{} 0 MiB", tuile_wgpu::format_name(plan)));
    }
    format!("imagery {}", parts.join(" + "))
}

/// `encoded 412 (3 RGBA8), 1.8 µs/block, 2 waiting`: the GPU encoder's
/// tiles since the session began (and those that had to stay RGBA8), its
/// cost of a block, and the uploads the last frame's encode lane left for a
/// later one. `None` without an encoder.
fn encode_line(
    stats: Option<tuile_wgpu::EncodeStats>,
    ns_per_block: Option<f64>,
    waiting: u32,
) -> Option<String> {
    let stats = stats?;
    Some(format!(
        "encoded {} ({} RGBA8), {:.1} µs/block, {waiting} waiting",
        stats.encoded,
        stats.fell_back,
        ns_per_block.unwrap_or(0.0) / 1_000.0
    ))
}

/// `2026-06-21 19:42 UTC · solar 19:43 · ×60`: the instant drawn, the local
/// apparent solar time under the eye, and the rate when it is not real time.
pub(crate) fn clock_line(instant: f64, rate: f64, lon: f64) -> String {
    let utc = tuile_atmosphere::clock::format_rfc3339(instant);
    let solar = tuile_atmosphere::clock::solar_time_hours(instant, lon);
    let minutes = (solar * 60.0).floor() as u32;
    let mut line = format!(
        "{} {} UTC · solar {:02}:{:02}",
        &utc[..10],
        &utc[11..16],
        minutes / 60 % 24,
        minutes % 60
    );
    if rate == 0.0 {
        line.push_str(" · paused");
    } else if rate != 1.0 {
        line.push_str(&format!(" · ×{rate}"));
    }
    line
}

#[cfg(test)]
mod held_tests {
    use super::{encode_line, held_line};

    /// The encodes' line: nothing without an encoder, else its counts, its
    /// cost of a block and what waits.
    #[test]
    fn the_encode_line_says_what_the_encoder_did() {
        assert_eq!(encode_line(None, None, 0), None);
        let stats = tuile_wgpu::EncodeStats {
            encoded: 412,
            fell_back: 3,
            blocks: 412 * 5_463,
            measured_ns_per_block: Some(1_812.0),
        };
        assert_eq!(
            encode_line(Some(stats), Some(1_812.0), 2).as_deref(),
            Some("encoded 412 (3 RGBA8), 1.8 µs/block, 2 waiting")
        );
    }
    use tuile_core::texels::ImageryFormat;

    /// The plan's format leads, the others follow, sizes in whole MiB.
    #[test]
    fn the_held_line_names_each_format() {
        assert_eq!(held_line(ImageryFormat::Bc7, &mut []), "imagery BC7 0 MiB");
        let mut held = [
            (ImageryFormat::Rgba8, 3 << 20, 9),
            (ImageryFormat::Bc7, 87_408 * 360, 360),
        ];
        assert_eq!(
            held_line(ImageryFormat::Bc7, &mut held),
            "imagery BC7 30 MiB (360 × 85 KiB) + RGBA8 3 MiB (9 × 341 KiB)"
        );
        assert_eq!(
            held_line(
                ImageryFormat::Rgba8,
                &mut [(ImageryFormat::Rgba8, 349_524 * 360, 360)]
            ),
            "imagery RGBA8 120 MiB (360 × 341 KiB)"
        );
    }
}
