// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! One frame: ease, stream, resolve, draw, present.
//!
//! The order in here is not arrangement, it is meaning. The camera is eased by
//! the measured frame duration before anything reads it; the stream is drained
//! and this frame's share of uploads taken before the selection is resolved,
//! because a tile that arrived this frame must be drawable this frame; and the
//! backdrop is drawn before the selection so that ground is never bare.

use super::{App, DIAGNOSTICS};

use std::fmt;
use tuile_wgpu::OverlayVertex;

impl App {
    /// Renders one frame — unless the window is hidden.
    ///
    /// The order of the calls below is not arrangement, it is meaning, and it is
    /// the reason this reads as a list rather than as prose. The camera is eased
    /// by the measured frame duration before anything reads it; this frame's
    /// share of uploads is taken before the selection is resolved, because a
    /// tile that arrived now must be drawable now; and the backdrop is drawn
    /// before the selection, so that ground is never bare.
    ///
    /// Apple's Metal driver leaks memory in proportion to the number of render
    /// passes created (gfx-rs/wgpu#8768), and nothing on the wgpu side reclaims
    /// it. A hidden window still accepts frames, and its surface does not block
    /// on vsync, so drawing into one burns render passes at CPU speed for no
    /// pixels: minutes of that exhausts the driver and takes the machine with
    /// it. Skipping the frame entirely is the workaround the ecosystem settled
    /// on (the wgpu examples carry the same guard).
    pub(super) fn render(&mut self) {
        self.render_as(false);
    }

    /// [`Self::render`], drawing the frame even when it would show the
    /// picture already on screen when `force` says so: a headless run that
    /// asks for a frame and reads it back.
    pub(super) fn render_as(&mut self, force: bool) {
        // Covered on a desktop, or not in front on a phone — where the system
        // ends an application that uses the GPU from the background.
        if self.occluded || !self.lifecycle.may_draw() {
            return;
        }
        let dt = self.start_the_frame();
        let after_a_frame = self.presented_last;
        let began = web_time::Instant::now();
        self.render_split = super::RenderSplit::default();
        let mut last = began;
        let uploads = tuile_core::metrics::metrics().uploads.get();
        // Before anything reads the viewport: the bar decides how much of
        // the frame the view has.
        self.lay_out_the_credits();
        self.open_the_shot();
        self.ease_the_camera(dt);
        // After the host spoke and the eye moved: whose sea is drawn, and
        // where this frame has it.
        self.keep_the_sea(dt);
        self.render_split.ease = super::RenderSplit::lap(&mut last);
        if self.active.is_none() {
            return;
        }
        self.take_this_frames_share_of_the_stream();
        self.lay_the_paint();
        self.render_split.stream = super::RenderSplit::lap(&mut last);
        // After the eye has moved for this frame — the host's drive, the
        // ease, a glide, a tape — so the packing origin is where it is drawn.
        self.upload_the_world_overlays();
        let indicator = self.the_loading_indicator();
        self.upload_the_control(indicator);
        // The instant this frame is lit for, and its sun: read whether or
        // not it is drawn, since the view published and the tape read them.
        self.light_the_frame();
        // Drawn only when the picture is not the one on screen: everything
        // a picture is made of has been brought up to date above, so the
        // comparison is of this frame's inputs against those of the
        // picture shown. When they agree, nothing is encoded, submitted or
        // presented, and the surface keeps its image.
        let picture = self.picture_inputs();
        let draw = force || self.records_every_frame() || self.repaint.due(&picture);
        self.render_split.scene = super::RenderSplit::lap(&mut last);
        let drew = if draw {
            self.upload_the_view();
            self.render_split.view = super::RenderSplit::lap(&mut last);
            let drew = self.draw_and_present();
            if drew.is_some() {
                self.repaint.shown(picture);
            }
            drew
        } else {
            None
        };
        self.presented_last = drew.is_some();
        self.develop_the_snapshots();
        self.note_what_needs_frames(indicator);
        self.tell_of_no_water();
        let Some((rendered, resolution, old_imagery)) = drew else {
            // Nothing new on screen: the once-a-second line still speaks,
            // of the picture that is there.
            if !draw {
                if let Some(resolution) = self.resolution {
                    self.tell_of_the_picture(false, resolution);
                    self.report_once_a_second(self.drawn.0, resolution);
                }
            }
            return;
        };
        #[cfg(feature = "offscreen")]
        {
            self.presented += 1;
        }
        self.count_the_frame(dt, after_a_frame);
        last = web_time::Instant::now();
        self.read_the_eyes();
        self.render_split.read = super::RenderSplit::lap(&mut last);
        self.resolution = Some(resolution);
        self.imagery.worn = super::imagery::Worn {
            drawn: rendered,
            old: old_imagery,
        };
        self.tell_of_the_picture(true, resolution);
        self.note_the_turn_over(old_imagery);
        // After the draw, and deliberately: neither of these is drawing, and
        // both want the whole of `self` while the drawn tiles still borrow the
        // pump.
        self.note_what_could_not_be_drawn(resolution);
        self.record_the_traced_frame();
        self.record_the_session_frame();
        self.publish_the_view(Some((
            rendered,
            resolution.coarser == 0 && resolution.lost == 0,
        )));
        self.report_once_a_second(rendered, resolution);
        // The distributions a mean and a peak cannot give: what a frame's
        // work took, how far apart frames were, what one uploaded. Through
        // the facade, into the endpoint and the push alike.
        self.render_split.total = began.elapsed();
        metrics::histogram!("tuile_frame_time_seconds").record(began.elapsed().as_secs_f64());
        metrics::histogram!("tuile_frame_uploads").record(
            tuile_core::metrics::metrics()
                .uploads
                .get()
                .saturating_sub(uploads) as f64,
        );
    }

    /// Tells the page what this turn's picture lacks, in the task that drew
    /// it.
    fn tell_of_the_picture(&self, drawn: bool, resolution: tuile_wgpu::Resolution) {
        let Some(active) = self.active.as_ref() else {
            return;
        };
        // Looked for where a page listens, and nowhere else: it is a walk
        // over the picture.
        if !crate::desktop::tells_pictures() {
            return;
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        crate::desktop::picture(&crate::desktop::Picture {
            drawn,
            answered: self
                .view_sends
                .answered_by(active.pump.generation_selected()),
            coarser: count(resolution.coarser),
            lost: count(resolution.lost),
            bare: count(resolution.bare),
            under_draped: count(resolution.under_draped),
            changing: count(active.pump.fading() + active.pump.sliding()),
            unchosen: self.unchosen_share(),
            former: count(self.imagery.former()),
            view: self.view_of_the_picture(),
        });
    }

    /// What puts a point of the world on the picture, for the page.
    fn view_of_the_picture(&self) -> crate::desktop::PictureView {
        let camera = self.controller.camera;
        let clearance = self.controller.height_above_ground();
        // Shares of the whole canvas, the credits' bar included.
        let (width, height) = self.frame_size();
        let share = |n: u32, of: f64| f64::from(n) / of.max(1.0);
        let drawn_in = self.picture();
        crate::desktop::PictureView {
            origin: camera.position.to_array(),
            view_proj: camera.view_proj_with_clearance(camera.position, self.aspect(), clearance),
            picture: [
                share(drawn_in.x, width),
                share(drawn_in.y, height),
                share(drawn_in.width, width),
                share(drawn_in.height, height),
            ],
        }
    }

    /// The share of the ground on screen that no tile drawn is on.
    fn unchosen_share(&self) -> Option<f32> {
        let camera = &self.controller.camera;
        let (width, height) = self.viewport();
        let view = camera.view_state(glam::DVec2::new(width, height));
        self.active.as_ref()?.pump.unchosen_share(&view)
    }

    /// Whether every frame is drawn, changed or not: a session being
    /// recorded or traced keeps a picture of each, and a tape flown or held
    /// moves the camera one recorded frame at a time.
    pub(super) fn records_every_frame(&self) -> bool {
        self.recording.tape.is_some()
            || self.recording.session.is_some()
            || self.recording.trace.is_some()
            || self.recording.replay.is_some()
            || self.shutter.busy()
    }

    /// Whether the session still has work to do for the view: the server
    /// has not said the view converged (I3), or what it delivered waits for
    /// an upload. While it has, every turn looks for what lands.
    pub(super) fn loading_now(&self) -> bool {
        self.session.is_some()
            && self
                .active
                .as_ref()
                .is_some_and(|a| !a.pump.converged || a.pump.pending_uploads() > 0)
    }

    /// Whether a host's sheets for the ground are still on their way.
    pub(super) fn paint_laying(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.renderer.paint_laying())
    }

    /// What this frame's picture would be drawn from: see
    /// [`super::demand::Picture`].
    fn picture_inputs(&self) -> super::demand::Picture {
        let picture = self.picture();
        let atmosphere = self.atmosphere;
        super::demand::Picture {
            eyes: self.eyes(),
            instant: self.instant,
            settings: super::demand::Settings {
                size: self.active.as_ref().map_or((0, 0), |a| a.size),
                picture: (picture.x, picture.y, picture.width, picture.height),
                clearance: self.controller.height_above_ground(),
                content: self.active.as_ref().map_or(0, |a| a.pump.revision()),
                overlays: self.overlays_made_of.unwrap_or(0),
                shapes: self.shapes_revision,
                shadows: self.shadows,
                paint: self.paint.as_ref().map(|paint| super::demand::Paint {
                    strength: paint.strength,
                    bounds: paint.bounds,
                    sheets: std::sync::Arc::as_ptr(&paint.sheets) as usize,
                    laying: self.paint_laying(),
                }),
                atmosphere,
                air: self.air,
                air_shown: self.nav.atmosphere_enabled(),
                sea: self.sea_drawn().copied(),
                view: (
                    self.views.diagnostic,
                    self.tile_labels.forced,
                    self.views.wireframe,
                ),
            },
        }
    }

    /// Closes the previous frame's clock and opens this one's.
    ///
    /// Returns the interval, which is the only number the easing is allowed to
    /// depend on.
    fn start_the_frame(&mut self) -> std::time::Duration {
        let dt = self.pacing.last_frame.elapsed();
        self.pacing.last_frame = web_time::Instant::now();
        dt
    }

    /// Counts a frame that reached the screen, `dt` after the top of the
    /// turn before. The interval is a frame's only when that turn presented
    /// too: the time a still view spent showing one picture is no stutter.
    fn count_the_frame(&mut self, dt: std::time::Duration, after_a_frame: bool) {
        let m = tuile_core::metrics::metrics();
        m.frames.inc();
        if after_a_frame {
            m.frame_seconds.record(dt);
            m.worst_frame_millis.record(dt.as_secs_f64() * 1000.0);
            metrics::histogram!("tuile_frame_interval_seconds").record(dt.as_secs_f64());
        }
    }

    /// Gives an embedding application the frame before it is prepared, and
    /// carries out what it asked for.
    ///
    /// The host is taken out of `self` for the call and put back after: it is
    /// handed the camera and the preload list, which live in `self` too, and
    /// one of them has to let go. Taking the host is the cheap end — a box
    /// moved twice — and it also means a host that panics does not leave a
    /// half-borrowed application behind.
    fn ask_the_host(&mut self, dt: std::time::Duration) {
        let Some(mut host) = self.frame_host.take() else {
            return;
        };
        let (w, h) = self.viewport();
        let mut camera =
            crate::frame_host::HostCamera::new(self.controller.camera, self.fixed_aspect)
                .with_altitude_range(self.controller.min_altitude, self.controller.max_altitude);
        let mut preload = std::mem::take(&mut self.preload);
        preload.clear();
        // Overlays are the other way round: taken out and put back as they
        // are, because a layer the host does not touch this frame keeps what
        // it had.
        let mut overlays = std::mem::take(&mut self.overlays);
        {
            let mut frame = crate::frame_host::HostFrame {
                camera: &mut camera,
                preload: &mut preload,
                overlays: &mut overlays,
                atmosphere: &mut self.atmosphere,
                sea: &mut self.sea,
                paint: &mut self.paint,
                shadows: &mut self.shadows,
                wall: super::wall_seconds(),
                viewport: (w as u32, h as u32),
                // The viewer's own relief, the one the controller keeps its
                // floor against: a host placing anything on the ground
                // measures the same terrain the viewer is drawing, not a
                // second idea of it.
                ground: self.controller.ground().map(|g| g.as_ref()),
            };
            host.before_frame(dt.as_secs_f64(), &mut frame);
        }
        // The bounds first: a place this frame is held to the new ones.
        let (min, max) = camera.taken_altitudes();
        if let Some(min) = min {
            self.controller.min_altitude = min;
        }
        if let Some(max) = max {
            self.controller.set_max_altitude(max);
        }
        match camera.taken() {
            Some(crate::frame_host::Asked::Drive(pose)) => self.controller.drive(pose),
            // Placing is a jump with the floor kept, and it ends any glide:
            // two things moving the same eye is the one state nobody can
            // reason about.
            Some(crate::frame_host::Asked::Place(pose)) => {
                self.flight = None;
                self.controller.jump_to(pose);
            }
            Some(crate::frame_host::Asked::Release) => self.controller.release(),
            None => {}
        }
        // A shape the host set survives the frame; one it said nothing about
        // is whatever it was.
        if let (aspect, true) = camera.taken_aspect() {
            self.fixed_aspect = aspect;
        }
        self.preload = preload;
        self.overlays = overlays;
        self.frame_host = Some(host);
    }

    /// Hands this frame's overlay layers to the renderer, packed against the
    /// eye.
    ///
    /// Only when a host changed something: a layer set once and left alone is
    /// drawn every frame from the buffers it is already in, which is the
    /// whole point of layers. The view is built against the origin the set
    /// was packed at, so it stays where it was put while the eye moves; once
    /// the eye is [`super::OVERLAY_REBASE_METRES`] from that origin, the set
    /// is packed again against the eye, to keep its f32 offsets short.
    ///
    /// Grounded shapes are placed first, on the ground as last drawn
    /// (`frame_host::OverlayLayers::set_grounded`): a shape placed again is
    /// uploaded with the set, the new buffers made before the old are let
    /// go, so the frame before shows it where it stood and the frame after
    /// where it stands — never neither.
    ///
    /// A faulty mesh is reported and the **previous** set stays on screen.
    /// The alternative is a frame with no overlays in it, which for a host
    /// whose HUD is an overlay is a frame with no HUD.
    fn upload_the_world_overlays(&mut self) {
        let eye = self.controller.camera.position;
        // Before the layers are taken: a change made before the session is up
        // waits for it rather than being marked done and lost.
        let Some(active) = self.active.as_mut() else {
            return;
        };
        // The grounded shapes, placed on the ground as drawn before anything
        // is uploaded: the surface read again only when the pump's revision
        // moved, and only the shapes whose ground changed placed again.
        if self.overlays.has_grounded() {
            let revision = active.pump.revision();
            if self.ground.1 != Some(revision) {
                self.ground = (active.pump.drawn_surface(&self.ground.0), Some(revision));
            }
            self.overlays.place_on(&self.ground.0);
        }
        let world = &mut active.world_overlay;
        if self.overlays.changed() {
            let meshes = self.overlays.taken();
            if let Err(e) = world.set_meshes(&active.gpu, &meshes, eye, None) {
                tracing::warn!("the host's overlays were refused, keeping the last set: {e}");
            }
            self.shapes_revision += 1;
        } else if !world.is_empty() && super::overlays_need_rebase(eye, world.origin()) {
            world.rebase(&active.gpu, eye);
            self.shapes_revision += 1;
        }
    }

    /// Moves the eye toward where the gestures have put it, and watches how it
    /// went.
    fn ease_the_camera(&mut self, dt: std::time::Duration) {
        let before = self.controller.camera.position;
        // Before the ease: a host that drives sets the pose this frame is
        // drawn and traversed from, and the ease then finds nothing to do.
        self.ask_the_host(dt);
        self.controller.advance(dt.as_secs_f64());
        // A glide puts the eye where it is due, frame by frame.
        if let Some(flight) = self.flight {
            let (view, over) = flight.at(web_time::Instant::now());
            crate::steer::jump(&mut self.controller, view.camera());
            if over {
                self.flight = None;
            }
        }
        self.record_the_pacing(before, dt);
        // A tape, if one is running, overrides the camera the gestures produced
        // — so the render, the traversal and the log line all come from the
        // same recorded numbers, with nothing to drift between them.
        self.run_the_tape();
        self.play_the_scene();
        self.watch_for_a_sudden_turn();
    }

    /// Uploads the next part of a host's colours for the ground, in what the
    /// tiles left of the frame's upload deadline.
    fn lay_the_paint(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if !active.renderer.paint_laying() {
            return;
        }
        let deadline = active.pump.deadline(self.refresh_hz);
        let tiles = active.pump.last_uploads();
        let left = tuile_core::budget::FrameDeadline {
            bytes: deadline
                .bytes
                .minus(tuile_core::budget::Bytes(tiles.uploaded_bytes)),
            time: tuile_core::budget::Micros(
                deadline.time.0.saturating_sub(tiles.upload_wall_micros),
            ),
            ..deadline
        };
        active.renderer.lay_paint(&active.gpu, left);
    }

    /// Sends the camera, takes whatever the server has produced up to this
    /// frame's upload budget, and counts what that cost.
    fn take_this_frames_share_of_the_stream(&mut self) {
        let cam = self.controller.camera;
        // One view per eye: the traversal selects the union, at the detail the
        // most demanding eye needs, and every eye is drawn from it.
        let height = self.controller.height_above_ground();
        self.lands_in = self.landing.of(&cam, height, web_time::Instant::now());
        let views = self.eye_views();
        self.uploaded = 0;
        // The views ahead first: the step this camera starts reads them.
        if !self.views.freeze && self.active.is_some() {
            self.send_the_views_ahead();
        }
        // Anti-jitter: render origin = eye, so the f32 the GPU sees is small.
        let origin = cam.position;
        let sea_drawn = self.sea_drawn().is_some();
        let Some(active) = self.active.as_mut() else {
            return;
        };
        self.stats.frames += 1;
        // The shell too, and forgetting it is why it was invisible: the pump
        // rebases the tiles it owns, the shell is not one of them, and a mesh
        // still anchored to the Earth's centre while the view is relative to
        // the eye is drawn six thousand kilometres from where it belongs. And
        // before the session is up: on a phone the shell is the whole first
        // frame.
        active.shell.rebase(&active.gpu.queue, origin);
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let before = active.pump.prepared_count();
        // This frame's upload deadline, from the display's refresh (I18):
        // only the render side knows its frame.
        let deadline = active.pump.deadline(self.refresh_hz);
        // The frame's streaming step, shared with the headless tests — send the
        // camera, take this frame's share of uploads, rebase. Freezing simply
        // withholds the camera, which is what makes `F` a test of the renderer
        // against a fixed selection.
        // The camera goes to the server when it moved, while the view has
        // work left, and once a heartbeat otherwise: a still, converged
        // view's step answers nothing new, and each one costs the server a
        // traversal and a decision (`demand::ViewSends`).
        let now = web_time::Instant::now();
        let loading = !active.pump.converged || active.pump.pending_uploads() > 0;
        let send = !self.views.freeze && self.view_sends.due(&views, loading, now);
        // No sea stated, none derived nor held.
        active.pump.set_sea_drawn(&active.gpu, sea_drawn);
        let uploaded = if send {
            if self.view_sends.moved(&views) {
                self.view_sends.asked_as(active.pump.generation_sent() + 1);
            }
            self.view_sends.sent(&views, now);
            self.landing.sent(active.pump.generation_sent() + 1, now);
            active
                .pump
                .advance(&mut session.stream, &active.gpu, &views, origin, deadline)
        } else {
            // The origin first: what the pump stitches is for this frame's eye.
            active.pump.rebase(&active.gpu.queue, origin);
            active.pump.pump(&mut session.stream, &active.gpu, deadline)
        };
        self.landing
            .answered(active.pump.generation_selected(), web_time::Instant::now());
        self.uploaded = uploaded;
        self.stats.uploads += uploaded as u64;
        // A drop in the prepared count is the server reclaiming: worth counting
        // separately from uploads, since a healthy session does far more of the
        // former than the latter once the view settles.
        self.stats.evictions +=
            (before + uploaded).saturating_sub(active.pump.prepared_count()) as u64;
    }

    /// Uploads the view matrix, the sun and the air — the first eye's, which
    /// is a window's only one.
    fn upload_the_view(&mut self) {
        let wall = self.recording.wall;
        let sky = self.sky_view();
        let mut atmosphere = self.atmosphere;
        // The atmosphere checkbox, over what the host asked.
        atmosphere.enabled &= self.nav.atmosphere_enabled();
        let views = self.view_uniforms();
        let eye = self.controller.camera.position;
        let points = self.points_frame();
        let splats = self.splats_frame();
        let sea = self.sea_drawn().copied();
        let Some(active) = self.active.as_mut() else {
            return;
        };
        active.renderer.set_points(&active.gpu.queue, &points);
        active.renderer.set_splats(&active.gpu.queue, &splats);
        // Every field back to front for this eye, before anything is
        // painted: a field is blended, and none is drawn before its first
        // order. Each field decides for itself whether the eye moved far
        // enough to matter, so a still frame writes nothing.
        active.pump.reorder_splats(&active.gpu.queue, eye);
        if let Some(view) = views.first() {
            active.renderer.set_view(&active.gpu.queue, view);
            // The sea stated, from this frame's render origin, the eye
            // (`view_uniforms`).
            let sea = sea.as_ref().map(|field| tuile_wgpu::SeaFrame {
                field,
                origin: eye,
                eye,
            });
            active.renderer.set_sea(&active.gpu.queue, sea.as_ref());
            // A host's colours over the ground, within what the budget
            // leaves the frame beside its targets and the sun's maps.
            let others = active.targets.local_tone_bytes() + active.renderer.shadow_map_bytes();
            let room = self
                .profile
                .budget()
                .pool
                .hard_limit
                .0
                .saturating_sub(others);
            let asked = self.paint.as_ref();
            let laid = asked.filter(|paint| paint.bytes() <= room);
            let said = active
                .renderer
                .set_paint(&active.gpu, laid.map(|paint| (paint, eye)))
                .map_err(|why| why.to_string());
            let refused = if laid.is_some() == asked.is_some() {
                said.err()
            } else {
                Some("the graphics budget has no room for the ground's paint".to_owned())
            };
            if refused != self.paint_refused {
                match &refused {
                    Some(why) => tracing::warn!("the host's paint is not laid: {why}"),
                    None => tracing::info!("the host's paint is laid, or asked for no more"),
                }
                self.paint_refused = refused;
            }
        }
        // Whether the layer shown is a photograph, or the ground's own
        // colour: whether a look that shades a photograph has one to shade.
        let layer = self.imagery.layers.get(self.imagery.layer);
        let pictures = layer.map(|layer| layer.pictures).unwrap_or_default();
        active.renderer.set_ground_pictures(pictures);
        active
            .renderer
            .draw_atmosphere(&active.gpu, &atmosphere, &sky, wall);
        // The picture's local tone and the knee its highlights are rolled
        // off at, where the frame draws one (`tuile_wgpu::TonePath`).
        active.targets.set_local_tone(
            &active.gpu,
            atmosphere.look.local_tone,
            atmosphere.look.highlight_knee,
        );
        // What it holds, off the budget's pool, whenever that changes: the
        // frame made, the window resized — the sun's maps, while shadows
        // are drawn, made, resized or let go of, and a host's paint.
        let bytes = active.targets.local_tone_bytes()
            + active.renderer.shadow_map_bytes()
            + active.renderer.paint_bytes();
        if bytes != self.frame_reserved {
            self.frame_reserved = bytes;
            super::gestures::Carry::send(
                self,
                tuile_core::protocol::ClientMessage::ReserveFrame { bytes },
            );
        }
    }

    /// Puts the eye and the instant of the scene being played, at the
    /// second of picture this frame shows, and draws its trails and names
    /// on that picture: after the gestures, the glide and a tape, as a tape
    /// overrides them.
    fn play_the_scene(&mut self) {
        let wall = self.frame_wall();
        let (width, height) = self.viewport();
        let Some(play) = self.scene_play.as_mut() else {
            return;
        };
        let shown = play.at(wall);
        tracing::trace!(shown_s = shown.shown_s, "the scene played");
        if let Some(camera) = shown.camera {
            crate::steer::jump(&mut self.controller, camera);
        }
        if let Some(instant) = shown.instant {
            self.atmosphere.clock.set(instant, wall);
        }
        // On the eye this frame is drawn from, wherever it was put.
        play.draw_marks(
            shown.shown_s,
            &self.controller.camera,
            [width, height],
            &mut self.overlays,
        );
    }

    /// Exposes the frame as the scene's keys say, before the host speaks: a
    /// host that states a compensation of its own has the last word.
    fn open_the_shot(&mut self) {
        if self.active.is_none() {
            return;
        }
        let wall = self.frame_wall();
        if let Some(stops) = self.compensation.at(wall) {
            self.atmosphere.look.compensation_ev = stops;
        }
    }

    /// The frame's instant, from the scene's clock — after the host, which
    /// may have set it; the wall a replayed frame was drawn at, in a replay —
    /// and the sun it puts in the sky.
    fn light_the_frame(&mut self) {
        let wall = self.frame_wall();
        // The imagery crossfade's time: the frame's own instant — a replayed
        // frame's when one is flown — and never back, so a wall clock set
        // back holds the fades rather than undoing them.
        if let Some(active) = self.active.as_mut() {
            let at = tuile_core::budget::Micros((wall.max(0.0) * 1e6) as u64);
            active.pump.set_time(at.max(active.pump.time()));
        }
        // The flat light's sun, for the path without an atmosphere, is the
        // atmosphere's own.
        let light =
            tuile_wgpu::SceneLight::of(&self.atmosphere, wall, self.controller.camera.position);
        self.instant = light.instant;
        self.sun = light.sun;
    }

    /// How big a point cloud's points are drawn: the cloud's spacing in
    /// metres, never wider on screen than the error a tileset is traversed
    /// at — what the reference clients draw.
    fn points_frame(&self) -> tuile_wgpu::PointsFrame {
        let (w, h) = self.viewport();
        tuile_wgpu::PointsFrame {
            picture_px: [w as u32, h as u32],
            fovy_rad: self.controller.camera.fovy as f32,
            size: tuile_wgpu::PointSize::attenuated(crate::surface::TILESET_ERROR_PX as f32),
        }
    }

    /// How this frame projects its fields of gaussian splats: the camera's
    /// own view matrix, which the view uniform does not carry, and the
    /// picture the ellipses are sized in.
    fn splats_frame(&self) -> tuile_wgpu::SplatsFrame {
        let (w, h) = self.viewport();
        let cam = self.controller.camera;
        tuile_wgpu::SplatsFrame {
            // About the same render origin the view uniform is about, which
            // is the eye: a field placed about any other origin would sit
            // beside its own ground.
            view: cam.view_matrix(cam.position),
            picture_px: [w as u32, h as u32],
            fovy_rad: cam.fovy as f32,
            ..Default::default()
        }
    }

    /// What the camera sees, for the sky: the first eye.
    fn sky_view(&self) -> tuile_wgpu::SkyView {
        let cam = self.controller.camera;
        let (_, h) = self.viewport();
        let eye = cam.position;
        let height = tuile_core::geo::ecef_to_geodetic(eye).height;
        tuile_wgpu::SkyView {
            eye,
            render_origin: cam.position,
            forward: cam.direction,
            up: cam.up,
            fov_y: cam.fovy,
            aspect: f64::from(self.aspect()),
            height_px: h as u32,
            ground_height: height - self.controller.height_above_ground(),
        }
    }

    /// Each eye's view matrix, sun and air, against the one render origin
    /// every tile is rebased onto: the camera's.
    fn view_uniforms(&self) -> Vec<tuile_wgpu::ViewUniform> {
        let cam = self.controller.camera;
        let origin = cam.position;
        let aspect = self.aspect();
        let clearance = self.controller.height_above_ground();
        let light = tuile_wgpu::SceneLight {
            instant: self.instant,
            sun: self.sun_over_the_ground(),
        };
        // The closed-form haze is the path without the physical atmosphere
        // when the person turned it off; a host that turns the atmosphere
        // off (`HostFrame::atmosphere`) asks for no air at all, as the
        // checkbox does. With the physical atmosphere drawn, the shader
        // never reads this strength. Strength 0 is what turns it off, so the
        // checkbox needs no second path through the renderer — the shader
        // already short-circuits on it.
        let strength = tuile_wgpu::haze_strength(&self.atmosphere, self.nav.atmosphere_enabled());
        let params = view_params(
            self.views.diagnostic,
            self.views.lighting,
            self.tile_labels.forced,
        );
        self.eyes()
            .iter()
            .map(|eye| {
                tuile_wgpu::ground_view(
                    // The controller's own projection, which places the near
                    // plane against the ground; an eye is the camera moved
                    // sideways, at the same clearance.
                    eye.view_proj_with_clearance(origin, aspect, clearance),
                    &light,
                    params,
                    eye.position,
                    origin,
                    &self.air,
                    strength,
                )
            })
            .collect()
    }

    /// Adds the outline of the picked terrain tile to the labels' overlay.
    fn outline_the_picked_tile(&mut self, tile: (u32, u64, u64)) {
        use tuile_core::geo::{geodetic_to_ecef, Geodetic};
        let cam = self.controller.camera;
        let clearance = self.controller.height_above_ground();
        let view_proj = glam::Mat4::from_cols_array(&cam.view_proj_with_clearance(
            cam.position,
            self.aspect(),
            clearance,
        ));
        let scale = self.active.as_ref().map_or(1.0, |a| a.scale);
        let size = self.viewport();
        let ecef = |lon: f64, lat: f64| {
            geodetic_to_ecef(Geodetic {
                lon,
                lat,
                height: 0.0,
            }) - cam.position
        };
        // Unclipped: the pixel a ground point lands on, `None` behind the eye.
        let project = |lon: f64, lat: f64| {
            let at = ecef(lon, lat);
            let clip = view_proj * glam::Vec4::new(at.x as f32, at.y as f32, at.z as f32, 1.0);
            (clip.w > 1e-6).then(|| {
                (
                    (f64::from(clip.x / clip.w) + 1.0) / 2.0 * size.0,
                    (1.0 - f64::from(clip.y / clip.w)) / 2.0 * size.1,
                )
            })
        };
        let (w, s, e, n) = tuile_ui::reservoir::tile_rect(tile.0, tile.1, tile.2);
        let distance = ecef((w + e) / 2.0, (s + n) / 2.0).length();
        let colour = tuile_core::metrics::budget()
            .and_then(|b| b.score_held)
            .and_then(|h| {
                tuile_ui::reservoir::terrain_tiles(&h)
                    .get(&tile)
                    .map(|t| tuile_ui::reservoir::state_colour(t.state, t.terms.score))
            })
            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let o = tuile_ui::reservoir::outline(tile, colour, &project, size, distance, scale);
        self.tile_labels.background.extend(o.mesh);
        self.tile_labels.placed.extend(o.labels);
    }

    /// Builds the on-screen control's geometry for the camera as it now stands,
    /// so the needle agrees with the frame it is drawn over.
    fn upload_the_control(&mut self, indicator: Option<tuile_ui::Spinner>) {
        let ui = self.ui_frame();
        // The tiles' labels, placed for the camera as it now stands.
        if self.tile_labels.tiles.is_empty() {
            self.tile_labels.placed.clear();
            self.tile_labels.background.clear();
        } else {
            let cam = self.controller.camera;
            let clearance = self.controller.height_above_ground();
            let view_proj = glam::Mat4::from_cols_array(&cam.view_proj_with_clearance(
                cam.position,
                self.aspect(),
                clearance,
            ));
            let scale = self.active.as_ref().map_or(1.0, |a| a.scale);
            let view = self.viewport();
            self.tile_labels
                .place(&view_proj, cam.position, view, scale);
        }
        // The tile picked in the budget window's reservoir: its outline (or
        // an arrow to it) over the view, lines in the overlay — nothing in
        // the ground's mesh, and nothing at all without a pick.
        if let Some(tile) = self.panels[super::budget_screen::RESERVOIR]
            .window
            .selected()
        {
            self.outline_the_picked_tile(tile);
        }
        let Some(active) = self.active.as_mut() else {
            return;
        };
        // The control reads the camera as it now stands, so the needle and the
        // horizon bar agree with the frame they are drawn over. Drawn in its
        // own units and placed in the safe area — see `UiFrame`.
        let controls = if self.controls {
            self.nav.mesh(ui.size, &self.controller)
        } else {
            Vec::new()
        };
        // The credits bar's background first, already in device pixels.
        let bar = self.credits.layout();
        let mut nav_mesh: Vec<OverlayVertex> = bar
            .map(|bar| bar.background.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|v| OverlayVertex {
                position: v.position,
                color: v.color,
            })
            .collect();
        nav_mesh.extend(controls.into_iter().map(|v| OverlayVertex {
            position: ui.from(v.position),
            color: v.color,
        }));
        // The tiles' labels' backgrounds, over the view.
        nav_mesh.extend(self.tile_labels.background.iter().map(|v| OverlayVertex {
            position: v.position,
            color: v.color,
        }));
        // The budget window's background, over the view and the control.
        if let Some(panel) = self.panels[super::budget_screen::BOARD].window.layout() {
            nav_mesh.extend(panel.mesh.iter().map(|v| OverlayVertex {
                position: v.position,
                color: v.color,
            }));
        }
        // The loading indicator over everything, already in device pixels.
        if let Some(spinner) = indicator {
            nav_mesh.extend(spinner.mesh().into_iter().map(|v| OverlayVertex {
                position: v.position,
                color: v.color,
            }));
        }
        // And their text over their backgrounds: the bar's line, the
        // budget window's table.
        let masks: Vec<tuile_wgpu::OverlayMask<'_>> = bar
            .and_then(|bar| bar.label.as_ref())
            .into_iter()
            .chain(self.tile_labels.placed.iter())
            .chain(
                self.panels[super::budget_screen::BOARD]
                    .window
                    .layout()
                    .into_iter()
                    .flat_map(|p| p.labels.iter()),
            )
            .map(|label| tuile_wgpu::OverlayMask {
                width: label.mask.width,
                height: label.mask.height,
                coverage: &label.mask.coverage,
                position: label.position,
                color: label.color,
            })
            .collect();
        // The budget panel's layer on top, after all of that.
        let top = self.panels[super::budget_screen::BOARD]
            .window
            .layout()
            .map(|p| &p.on_top);
        // Uploaded only when made of something else than what is on the
        // GPU: a still frame's overlays are the last frame's, and writing
        // them again would be GPU work for an identical picture. What they
        // are made of is part of what the picture is (`demand::Settings`).
        let made_of = overlays_digest(
            active.size,
            &nav_mesh,
            &masks,
            top.map_or(&[], |t| t.mesh.as_slice()),
            top.map_or(&[], |t| t.labels.as_slice()),
        );
        if self.overlays_made_of == Some(made_of) {
            return;
        }
        self.overlays_made_of = Some(made_of);
        active
            .overlay
            .set_geometry(&active.gpu, &nav_mesh, active.size);
        active.overlay.set_masks(&active.gpu, &masks);
        super::budget_screen::set_layer(
            &mut active.overlay_on_top,
            &active.gpu,
            top.map_or(&[], |t| t.mesh.as_slice()),
            top.map_or(&[], |t| t.labels.as_slice()),
            active.size,
        );
    }

    /// Resolves what to draw, draws it, and hands the frame to the compositor.
    ///
    /// One method because the resolved tiles borrow the pump: choosing them and
    /// drawing them cannot be separated without either copying the list or
    /// resolving twice. Returns how many were drawn and how well, for the
    /// status line — and how many of them still wear imagery other than the
    /// layer now being served, which is how far a switch has left to go.
    fn draw_and_present(&mut self) -> Option<(usize, tuile_wgpu::Resolution, usize)> {
        let serving = self.imagery.generation;
        let views = self.view_uniforms();
        let picture = self.picture();
        // The whole frame, credits bar included: the overlay is laid out in
        // it.
        let viewport = self.frame_size();
        // The same clearance the tiles' view uniform is built with, so an
        // overlay and the ground share one clip space.
        let clearance = self.controller.height_above_ground();
        // The render origin: the eye (`view_uniforms`).
        let eye = self.controller.camera.position;
        // Whether this frame is due a picture of the recording, and the
        // frame index it carries.
        let snap = self.picture_due();
        // Whether this frame is a snapshot's, and what it is taken with.
        let shot = if self.shutter.take_armed() {
            self.exposure()
        } else {
            None
        };
        let labels_on = self.tile_labels.forced
            || super::tile_labels::WITH_LEVEL_VIEWS.contains(&self.views.diagnostic);
        // The host's shadows, where this frame can draw them.
        let drawn_shadows = self.shadows_drawn();
        // What the hosts' passes over the picture are asked for: the first
        // eye, through the ground's projection.
        let seen = {
            // The picture, not the window: its size is what the rays and the
            // depth are read against, its corner where `coord` starts.
            let letterbox = self.picture();
            let camera = self.controller.camera;
            super::extensions::Seen {
                camera,
                aspect: self.aspect(),
                viewport: (letterbox.width, letterbox.height),
                origin: (letterbox.x, letterbox.y),
                view_proj: camera.view_proj_with_clearance(
                    camera.position,
                    self.aspect(),
                    clearance,
                ),
                instant: self.instant,
                to_sun: self.sun.direction_ecef,
            }
        };
        let active = self.active.as_mut()?;
        active.picture_passes.frame(&active.gpu, &seen);
        // For any selected tile not yet uploaded, fall back to its nearest ready
        // ancestor so refinement never flashes the background.
        //
        // This host used to supply the parent function itself, by taking the
        // terrain encoding apart. That is right for a globe and silently wrong
        // for anything else: a 3D Tiles handle is an arena index, `z` came back
        // 0, the closure returned `None` at the first step and there was **no
        // fallback chain at all** — every unready tile reported lost, which is
        // the black square. The tree is the only thing that can answer, so the
        // server sends it and the pump reads it. Nothing here to get wrong.
        let resolving = web_time::Instant::now();
        let (drawn, resolution) = active.pump.resolve(&active.gpu);
        self.render_split.resolve = resolving.elapsed();
        if self.own_sea.is_some() {
            self.water = super::waves::water_of(&drawn, &self.controller, picture.aspect());
        }
        // The tiles the levels are written on, read off what is drawn:
        // the tiles drawn as themselves. An ancestor standing in fills only
        // the ground nothing finer covers, and its centre is most often
        // under the finer tiles, where its label would mislead.
        self.tile_labels.tiles.clear();
        if labels_on {
            self.tile_labels
                .tiles
                .extend(drawn.exact.iter().map(|t| (t.origin_ecef(), t.levels())));
        }
        // The 3D Tiles over the globe, from the same pump, and what their
        // tiles drawn credit, for the caption: those that stand for the
        // ground and those drawn with it, standing on it (a scene's
        // `ground: kept`).
        let replacing = &drawn.covering;
        let replacing_fallback = &drawn.covering_fallback;
        self.surfaces_drawn.clear();
        self.surfaces_drawn.extend(
            replacing
                .iter()
                .chain(replacing_fallback.iter())
                .chain(drawn.exact.iter())
                .chain(drawn.fallback.iter())
                .filter_map(|tile| tile.copyright.clone()),
        );
        let rendered = drawn.exact.len() + drawn.fallback.len();
        let old_imagery = drawn
            .exact
            .iter()
            .chain(drawn.fallback.iter())
            .filter(|tile| tile.imagery_source.is_some_and(|source| source != serving))
            .count();
        // The ground is cut where a tileset says it stands in its place, once
        // some of it is drawn — with that tileset alone on: another drawn
        // beside it, over ground that is not cut, would be left to fight that
        // ground by depth. The backdrop stays whole: behind everything, it is
        // what shows where the surface has nothing yet.
        let mut on = self.tilesets.slots.iter().filter(|slot| slot.on);
        let opening = match (on.next(), on.next()) {
            (Some(only), None) if !replacing.is_empty() || !replacing_fallback.is_empty() => {
                only.footprint
            }
            _ => None,
        };
        for tile in &drawn.backdrop {
            tile.open_under(&active.gpu, None);
        }
        for tile in drawn.exact.iter().chain(drawn.fallback.iter()) {
            tile.open_under(&active.gpu, opening);
        }
        active
            .renderer
            .set_ground_cut(&active.gpu, opening.is_some());
        // What casts a shadow: the surfaces drawn in place of the ground, and
        // the ground but where they stand. The ground kept beneath one is
        // never seen, and is not the same shape: left among the casters it
        // drew the shadow of nothing on the surface seen.
        let casting: Vec<&tuile_wgpu::PreparedTile> = if matches!(drawn_shadows, Ok(Some(_))) {
            let surfaces = || replacing.iter().chain(replacing_fallback.iter());
            let standing: Vec<(glam::DVec3, f64)> = surfaces()
                .map(|tile| tile.bounding_sphere_from(eye))
                .collect();
            // Cut along a stated footprint, the ground is already told apart
            // to the pixel.
            let seen = |tile: &&&tuile_wgpu::PreparedTile| {
                opening.is_some() || !stands_under(tile.bounding_sphere_from(eye), &standing)
            };
            let ground = drawn.exact.iter().chain(drawn.fallback.iter());
            surfaces().chain(ground.filter(seen)).copied().collect()
        } else {
            Vec::new()
        };
        // The sun's maps, when a host's shadows are drawn: fitted to the
        // ground this frame draws, as the film fits its own
        // (`tuile_film_gpu`'s `sun_of`), and drawn before the frame's pass,
        // which reads them. The render origin is the eye (`view_uniforms`),
        // so the spheres and the views are from it; how far they reach goes
        // by the eye's height over the ground under it: over the ellipsoid,
        // an eye 400 m above a 3 800 m summit got a map 60 km wide, 16 m a
        // texel, and a summit's shadow redrawn differently as each frame's
        // camera refitted it. A map reaches past the camera's box toward
        // the sun, for the casters this frame selected off screen
        // (`ViewState::casting`).
        //
        // The maps exist only while shadows are drawn. Their side is the
        // host's, or what the view needs (`sun_map::needed_side`), and
        // never more than the device binds nor than the graphics budget
        // grants the frame: what the pool's hard limit leaves beside the
        // local tone, the bound the budget holds a frame's reservation to
        // (`Budget::reserve_frame`). Their bytes are charged with the local
        // tone's (`upload_the_view`).
        let mut refused = drawn_shadows.err();
        let sun_fit = drawn_shadows.ok().flatten().and_then(|shadows| {
            let view = views.first()?;
            let to_sun = -glam::Vec3::from_slice(&view.sun_dir[..3]);
            let spheres = || casting.iter().map(|tile| tile.bounding_sphere_from(eye));
            let height = self.controller.height_above_ground().max(1.0);
            let rays = camera_rays(&self.controller.camera, picture.aspect() as f32);
            // As far up the sun's rays as the casters were selected.
            let sweep = tuile_core::sun_map::casters_sweep(height);
            let fit = |reach, side| {
                let reaches = [reach, sweep];
                let casters = spheres();
                tuile_wgpu::SunView::fitted_with_casters(to_sun, eye, casters, &rays, reaches, side)
            };
            // How far each map reaches, and the side it needs. A map
            // nothing drawn stands within reach of is not held: the next is
            // then the finest there is. Fitted on a map one texel across,
            // the texel is the width.
            let mut needed = shadows.side.unwrap_or(0);
            let mut reaches = Vec::with_capacity(tuile_core::sun_map::SUN_MAPS);
            for reach in tuile_core::sun_map::map_reaches(height) {
                if reaches.last() == Some(&reach) {
                    continue;
                }
                let Some(width) = fit(reach, 1).map(|map| f64::from(map.texel)) else {
                    continue;
                };
                if shadows.side.is_none() {
                    let size = (picture.width, picture.height);
                    needed = needed.max(tuile_wgpu::needed_side(size, width, width));
                }
                reaches.push(reach);
            }
            let maps = u32::try_from(reaches.len()).ok().filter(|n| *n > 0)?;
            let pool = self.profile.budget().pool.hard_limit.0;
            let granted = tuile_wgpu::side_within(
                pool.saturating_sub(
                    active.targets.local_tone_bytes() + active.renderer.paint_bytes(),
                ) / u64::from(maps),
                tuile_wgpu::SHADOW_TEXEL_BYTES,
            );
            let side = needed.min(granted);
            if side == 0 {
                refused = Some("the graphics budget grants the sun's maps nothing");
                return None;
            }
            active
                .renderer
                .hold_shadow_map(&active.gpu, Some(tuile_wgpu::ShadowMapSize { side, maps }));
            let side = active.renderer.shadow_map_size()?.side;
            let views = reaches.into_iter().filter_map(|reach| fit(reach, side));
            Some(tuile_wgpu::ShadowFrame::of(views, shadows.strength))
        });
        if refused != self.shadows_refused {
            match refused {
                Some(why) => tracing::warn!("the host's shadows are not drawn: {why}"),
                None if self.shadows.is_some() => tracing::info!("the host's shadows are drawn"),
                None => {}
            }
            self.shadows_refused = refused;
        }
        self.sun_map = sun_fit.as_ref().and_then(|fit| {
            let up = eye.normalize().as_vec3();
            let to_sun = -glam::Vec3::from_slice(&views[0].sun_dir[..3]);
            Some((
                fit.maps().next()?.texel,
                fit.maps().last()?.reach,
                up.dot(to_sun.normalize())
                    .clamp(-1.0, 1.0)
                    .asin()
                    .to_degrees(),
            ))
        });
        // The shapes' view, before the sun's maps: those standing in the scene
        // are drawn into them.
        active.world_overlay.set_view(
            &active.gpu.queue,
            &super::world_overlay_view(
                self.controller.camera,
                active.world_overlay.origin(),
                picture.aspect(),
                clearance,
            ),
        );
        active
            .renderer
            .set_shadows(&active.gpu.queue, sun_fit.as_ref());
        if let Some(fit) = &sun_fit {
            active.renderer.render_shadows(
                &active.gpu,
                fit,
                eye,
                casting.iter().copied(),
                Some(&active.world_overlay),
            );
        } else {
            // No frame reads them from here on (`set_shadows` above): the
            // maps go, and their charge with them.
            active.renderer.hold_shadow_map(&active.gpu, None);
        }
        // The floor behind the draw set, each tile in its own drape: `resolve`
        // has brought it onto the render origin with everything else.
        let backdrop = crate::backdrop::shell_enabled();
        let coarse: Vec<&tuile_wgpu::PreparedTile> = drawn.backdrop.clone();
        let wireframe = self.views.wireframe;
        let trace = self.recording.trace.is_some();
        // Space black.
        let clear = wgpu::Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let renderer = &active.renderer;
        let (overlay, overlay_on_top) = (&active.overlay, &active.overlay_on_top);
        let shell = &active.shell;
        // In a cell because the frame's two hooks are handed over together
        // and want it differently: the pass borrows it to draw, and the pass
        // that follows — the overlays' own depth — takes it mutably. The two
        // never run at once, which a cell says and the borrow checker cannot
        // see through two closures.
        let world = std::cell::RefCell::new(&mut active.world_overlay);
        let world_gpu = &active.gpu;
        let (picture_passes, pass_gpu) = (&active.picture_passes, &active.gpu);
        // The picture, inside whatever the window is: everything of the scene
        // is drawn in it, and the bars around it keep the clear.
        let box_ = picture;
        // What a frame draws over the globe: on screen, everything; in a
        // snapshot, what its settings list (see `shutter`).
        let paint_with = |pass: &mut wgpu::RenderPass<'_>, layers: crate::photo::Layers| {
            if box_.width != 0 && box_.height != 0 {
                // A plain clear outside, the scene in full inside: the
                // scissor keeps the bars, and the viewport maps the picture.
                pass.set_viewport(
                    box_.x as f32,
                    box_.y as f32,
                    box_.width as f32,
                    box_.height as f32,
                    0.0,
                    1.0,
                );
                pass.set_scissor_rect(box_.x, box_.y, box_.width, box_.height);
            }
            renderer.paint_replacing(
                pass,
                // The shell first — the only thing that can cover ground
                // before any tile has arrived at all — then the complete
                // coarse level, which turns a flat patch into blurry
                // imagery, then the fallback ancestors: each stands in for
                // ground that is not its own and must never win a pixel
                // from a surface that owns it. See `tuile_wgpu::Drawn`.
                backdrop
                    .then_some(shell)
                    .into_iter()
                    .chain(coarse.iter().copied()),
                // The 3D Tiles over the globe, before the globe's own
                // tiles: where they are drawn they replace the ground, which
                // keeps out of every pixel they took and covers the rest.
                replacing.iter().copied(),
                replacing_fallback.iter().copied(),
                drawn.exact.iter().copied(),
                // Last, testing depth and never writing it: an ancestor
                // borrowing ground it does not own must be occluded by the
                // planet in front of it. See `TileRenderer::render_fallback`.
                drawn.fallback.iter().copied(),
                // The 2-D control is drawn after the world overlays, below,
                // because it owns the last word in the picture.
                None,
                wireframe,
            );
            // A host's shapes, after the ground that may hide them. What asked
            // for `OverlaysOnly` is not here: it goes in the pass that
            // follows, which has a depth of its own.
            if layers.shapes {
                let world = world.borrow();
                world.render_in_scene(renderer, pass);
                world.render_with_shadows(renderer, pass);
            }
            // The hosts' passes over the picture, over the scene they veil;
            // after the frame's pass where one reads the distance.
            picture_passes.render(pass);
        };
        // What is drawn over the picture once it is written: the display's
        // own, which no exposure touches (`tuile_wgpu::Over`).
        let over_with = |pass: &mut wgpu::RenderPass<'_>, layers: crate::photo::Layers| {
            if !layers.controls {
                return;
            }
            // The on-screen control, over everything and in the whole frame:
            // it is laid out in device pixels, not in the picture.
            if box_.width != 0 && box_.height != 0 {
                let (w, h) = (viewport.0 as f32, viewport.1 as f32);
                pass.set_viewport(0.0, 0.0, w, h, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, w as u32, h as u32);
            }
            overlay.render(pass);
            overlay_on_top.render(pass);
        };
        let on_screen = crate::photo::Layers {
            shapes: true,
            hud: true,
            controls: true,
        };
        let paint = |pass: &mut wgpu::RenderPass<'_>| paint_with(pass, on_screen);
        let over = |pass: &mut wgpu::RenderPass<'_>| over_with(pass, on_screen);
        // The overlays' own pass, on the frame's encoder once its pass has
        // closed: the HUD's mode needs a depth attachment the ground never
        // reached, and that is a second pass or nothing. Nothing when no
        // overlay asked for it — and then the frame's samples are discarded
        // once resolved rather than written out for a pass that never comes.
        let has_after = world.borrow().needs_own_depth() || picture_passes.reads_distance();
        let after = |encoder: &mut wgpu::CommandEncoder, frame: &tuile_wgpu::FramePass<'_>| {
            // The hosts' passes that read the distance, under the overlays.
            picture_passes.render_after(pass_gpu, encoder, frame);
            world.borrow_mut().render_overlays_only(
                world_gpu,
                encoder,
                frame.colour,
                Some(frame.resolve),
                frame.size,
                // The picture, not the frame: this pass is held to the same
                // rectangle the frame's own pass was, or a HUD laid out in
                // fractions of the film would be laid out in fractions of
                // the window instead.
                box_.into(),
            );
        };
        let outcome = match &mut active.screen {
            super::screen::Screen::Window(windowed) => {
                let surface = windowed.surface.as_ref()?;
                let window = &windowed.window;
                // The acquire, the pass, the submit and the present — including
                // the four ways a drawable can fail to arrive — belong to the
                // backend now. What is left here is the one winit call in the
                // sequence, and the choice of what goes into the frame.
                tuile_wgpu::draw_to_surface(
                    tuile_wgpu::FrameOnSurface {
                        gpu: &active.gpu,
                        surface,
                        targets: &active.targets,
                        clear,
                        trace: trace.then_some(&mut active.readback),
                        record: {
                            let ring = self.recording.pictures.as_mut().map(|p| &mut p.ring);
                            ring.zip(snap)
                        },
                    },
                    || super::setup::configure(surface, &active.gpu, active.format, active.size),
                    || window.pre_present_notify(),
                    paint,
                    Some(over),
                    has_after.then_some(after),
                )
            }
            // Every eye, from the one resolved set of tiles, each with its own
            // view: what one eye sees, the other is not left without.
            #[cfg(feature = "offscreen")]
            super::screen::Screen::Offscreen(offscreen) => {
                let _ = trace;
                let gpu = &active.gpu;
                let encoding = web_time::Instant::now();
                offscreen.draw(
                    gpu,
                    &active.targets,
                    &views,
                    |view| renderer.set_view(&gpu.queue, view),
                    clear,
                    (&paint, &over, has_after.then_some(&after)),
                );
                self.render_split.encode = encoding.elapsed();
                tuile_wgpu::Presented::Yes
            }
        };
        // The snapshot asked for: the same frame once more, into the
        // shutter's own texture, with only the layers its settings list.
        if let Some(exposure) = shot {
            let layers = exposure.layers;
            let taken = self.shutter.expose(
                &active.gpu,
                &active.targets,
                clear,
                (
                    |pass: &mut wgpu::RenderPass<'_>| paint_with(pass, layers),
                    |pass: &mut wgpu::RenderPass<'_>| over_with(pass, layers),
                    (has_after && layers.hud).then_some(after),
                ),
                exposure,
                picture,
            );
            if !taken {
                tracing::warn!("snapshot not taken: the last ones are still on their way");
            }
        }
        let _ = &views;
        if outcome == tuile_wgpu::Presented::Invalid {
            tracing::warn!("the surface refused the frame");
        }
        if outcome != tuile_wgpu::Presented::Yes {
            return None;
        }
        Some((rendered, resolution, old_imagery))
    }

    /// Reads a headless frame back, eye by eye, and scans it: see the
    /// `offscreen` module. A window's frame is on screen and is not.
    fn read_the_eyes(&mut self) {
        #[cfg(feature = "offscreen")]
        {
            let eyes = self.eyes();
            let picture = self.picture();
            if let Some(active) = self.active.as_mut() {
                if let super::screen::Screen::Offscreen(offscreen) = &mut active.screen {
                    offscreen.read(&active.gpu, &eyes, picture);
                }
            }
        }
    }

    /// The one line a person watching a globe wants, at most once a second.
    fn report_once_a_second(&mut self, rendered: usize, resolution: tuile_wgpu::Resolution) {
        let cam = self.controller.camera;
        if self.watch.last_log.elapsed().as_secs_f32() > 1.0 {
            self.watch_that_the_server_is_still_turning(cam);
        }
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if self.watch.last_log.elapsed().as_secs_f32() > 1.0 {
            // Captured before the reset below, because the rate printed further
            // down divides by it.
            let interval = self.watch.last_log.elapsed().as_secs_f64();
            self.watch.last_log = web_time::Instant::now();
            // The height over the ground the readout shows, measured once for
            // the readout and the telemetry's pose alike.
            let above_ground = self.controller.height_above_ground();
            // The camera's pose for the next push — the camera between the
            // eyes, never the device's location: see `crate::telemetry`.
            crate::telemetry::note_the_camera(&cam, above_ground);
            if let Some(bar) = self.statusbar.as_ref() {
                bar.refresh();
                // Where the eye is, and how it is held. The second half is what
                // a tilt-only bug needs: a position alone cannot reproduce one.
                let g = tuile_core::geo::ecef_to_geodetic(cam.position);
                bar.set_camera(g.lon, g.lat, above_ground, cam.heading(), cam.pitch());
            }
            let s = &active.pump.stats;
            let (_imagery_textures, imagery_bytes) =
                active.gpu.imagery.lock().expect("imagery textures").live();
            let budget = BudgetLine::of(
                tuile_core::metrics::budget().as_ref(),
                &self.profile.budget(),
            );
            // One line, and only what a person watching a globe would ask:
            // where am I, is the picture complete, is it sharp, and is the
            // engine still turning. Everything else — visited, culled, bytes,
            // cumulative counters — now lives behind `/metrics`, where a rate
            // can be taken instead of being subtracted by eye across two lines.
            let complete = Coverage::of(resolution);
            let sharpness = Sharpness::of(resolution);
            // The active view is named on every line, not only when it changes:
            // a diagnostic view left on is indistinguishable from a broken globe
            // for anyone reading the log later, including me an hour from now.
            let view = if self.views.diagnostic == 0 {
                String::new()
            } else {
                format!(" | VIEW: {}", DIAGNOSTICS[self.views.diagnostic].0)
            };
            // The clip planes, because ground beyond `far` is not drawn dark —
            // it is not drawn at all, and the black region that leaves is
            // indistinguishable from a tile that never arrived. `far` must stay
            // comfortably beyond the horizon distance printed beside it.
            let (near, far) = self
                .controller
                .camera
                .clip_planes(self.controller.height_above_ground());
            // The pacing, taken and reset here — this line defines the window
            // every other reader of those peaks sees.
            //
            // Two numbers, because they answer different questions and a
            // session needs both. `worst` is the longest frame in the last
            // second: it says the machine hitched. `jerk` is how much further
            // the eye travelled in its worst frame than an even pace would have
            // carried it: it says the hitch *reached the picture*. A large
            // `worst` with a `jerk` near one is a stall the easing absorbed,
            // which is the outcome being aimed at.
            let m = tuile_core::metrics::metrics();
            let worst = m.worst_frame_millis.take();
            let jerk = m.worst_camera_step.take();
            let drawn = m.frames.get();
            let since = drawn.saturating_sub(self.pacing.frames_at_last_log);
            self.pacing.frames_at_last_log = drawn;
            let pacing = format!(
                " | {:.0} fps, worst {worst:.0} ms, jerk {jerk:.1}x",
                since as f64 / interval.max(1.0e-3),
            );
            // The imagery levels drawn, as the level views colour them: the
            // numbers a soft picture is read by, beside the counts that say
            // whether it is complete.
            let levels = resolution.levels_line();
            // The sun's map, when the frame has one: how coarse, how far,
            // and how high the sun stands — what a shadow's edge and a
            // missing shadow are both read by.
            let sun_map = match self.sun_map {
                Some((texel, reach, elevation)) => format!(
                    " | sun map: {texel:.0} m/texel, reach {:.0} km, sun {elevation:.0}° up",
                    reach / 1000.0
                ),
                None => String::new(),
            };
            // Which origins are out of reach: the store serves alone there,
            // and only what it lacks waits for them to answer.
            let offline = match (m.terrain_offline.get() > 0, m.imagery_offline.get() > 0) {
                (false, false) => "",
                (true, false) => " | offline: terrain",
                (false, true) => " | offline: imagery",
                (true, true) => " | offline: terrain, imagery",
            };
            let mib = (active.pump.gpu_bytes as f32 + imagery_bytes as f32) / (1024.0 * 1024.0);
            let progress = crate::desktop::Progress {
                tiles: u32::try_from(rendered).unwrap_or(u32::MAX),
                bare: u32::try_from(resolution.bare).unwrap_or(u32::MAX),
                loading: s.requested,
                in_flight: budget
                    .0
                    .as_ref()
                    .map_or(0, |b| b.in_flight.iter().map(|(_, n)| n).sum()),
                coverage: &complete.to_string(),
                sharpness: &sharpness.to_string(),
                converged: budget.0.as_ref().map(|b| b.converged),
                mib,
                scale_milli: budget.0.as_ref().map_or(1_000, |b| b.sse_scale_milli),
                held_mib: budget.0.as_ref().map_or(0.0, |b| {
                    b.bytes.iter().map(|(_, [d, t])| d + t).sum::<u64>() as f32 / (1024.0 * 1024.0)
                }),
                target_mib: budget.1 as f32 / (1024.0 * 1024.0),
            };
            crate::desktop::progress(&progress);
            self.recording.record_the_progress(&progress);
            tracing::info!(
                "alt {:.0} km | ground {:.0} m | {} tiles, {complete}, {sharpness} | \
                 {} bare | {} loading | {:.0} MiB | {budget} | {levels} | \
                 near {:.0} m far {:.0} km{pacing}{sun_map}{offline}{view}",
                cam.altitude() / 1000.0,
                self.controller.height_above_ground(),
                rendered,
                resolution.bare,
                s.requested,
                mib,
                near,
                far / 1000.0,
            );
            let errors = std::mem::take(&mut active.pump.errors);
            self.stats.errors += errors.len() as u64;
            for err in errors {
                tracing::warn!("server: {err}");
            }
            // The tilesets over the globe, of the same session: their share
            // of what it draws and holds.
            if !self.surfaces.is_empty() {
                let m = tuile_core::metrics::metrics();
                tracing::info!(
                    "3D Tiles {:?} | {} drawn | {:.0} MiB",
                    self.surfaces.iter().map(|s| s.asset).collect::<Vec<_>>(),
                    m.tiles3d_selected.get(),
                    m.tiles3d_bytes.get() as f32 / (1024.0 * 1024.0),
                );
            }
        }
    }

    /// The **picture's** aspect ratio: the fixed shape a host asked for with
    /// `HostCamera::set_aspect`, or the frame's own in device pixels.
    ///
    /// The picture, not the window, because this is what reaches the
    /// projection: a camera held to 16:9 in a tall window sees 16:9 of world,
    /// and the bars above and below it are outside the picture entirely.
    fn aspect(&self) -> f32 {
        self.picture().aspect() as f32
    }

    /// Where the picture sits in the frame: the view (the frame above the
    /// credits bar, the whole frame without one) unless a host held the
    /// camera to an aspect, and then the largest rectangle of that shape,
    /// centred in the view.
    pub(super) fn picture(&self) -> crate::frame_host::Letterbox {
        let (w, h) = self.viewport();
        crate::frame_host::Letterbox::of((w as u32, h as u32), self.fixed_aspect)
    }

    /// Counts, and shouts about, ground the traversal asked for and nothing
    /// could draw.
    ///
    /// On screen that is the clear colour, and the clear colour is black — so
    /// this is the count that says the picture is *broken* rather than merely
    /// soft. Only on a change, because a per-frame warning during a hole buries
    /// its own onset.
    fn note_what_could_not_be_drawn(&mut self, resolution: tuile_wgpu::Resolution) {
        if resolution.coarser > 0 {
            self.stats.frames_with_gaps += 1;
        }
        // Ground the traversal asked for with nothing at all on its ancestor
        // chain to stand in. On screen that is the clear colour, and the clear
        // colour is black — so this is the count that says the picture is
        // *broken*, as opposed to merely soft. Shouted, and only on a change,
        // because a per-frame warning during a hole would bury its own onset.
        self.stats.holes = self.stats.holes.max(resolution.lost as u64);
        let shell = crate::backdrop::shell_enabled();
        match self.watch.ground.see(&resolution, shell) {
            super::pacing::GroundNote::Same => {}
            super::pacing::GroundNote::Holes => tracing::warn!(
                lost = resolution.lost,
                deepest = resolution.deepest_lost,
                coarser = resolution.coarser,
                exact = resolution.exact,
                frame = self.stats.frames,
                "BLACK GROUND: selected tiles with no ancestor to draw"
            ),
            super::pacing::GroundNote::Cleared => {
                tracing::info!(frame = self.stats.frames, "black ground cleared")
            }
        }
    }

    /// Reads the frame that was just drawn back off the GPU and files it beside
    /// the camera that produced it.
    ///
    /// **Blocks**, which is why tracing is opt-in: a frame that waits for its
    /// own readback runs at a fraction of the speed of the session being
    /// diagnosed.
    fn record_the_traced_frame(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if self.recording.trace.is_some() {
            let size = active.size;
            let camera = self.controller.camera;
            if let Some(pixels) = active.readback.take(&active.gpu, size) {
                if let Some(trace) = self.recording.trace.as_mut() {
                    // The camera first, then the picture taken under it — the
                    // order `Tape::push_image` documents, and what makes the two
                    // land on the same frame index.
                    trace.push(tuile_tape::Frame {
                        position: camera.position.to_array(),
                        direction: camera.direction.to_array(),
                        up: camera.up.to_array(),
                        fovy: camera.fovy,
                    });
                    trace.push_image(&pixels, size.0, size.1);
                }
            }
        }
    }

    /// Says so, loudly, if the camera is moving and the server is not.
    ///
    /// Every other server-sourced number is a *last received* value, and those
    /// all sit perfectly still when the server is dead — which is
    /// indistinguishable from a server with nothing to do. This one is not.
    fn watch_that_the_server_is_still_turning(&mut self, cam: tuile_camera::GlobeCamera) {
        // No session, no server to have stopped.
        if self.session.is_none() {
            return;
        }
        // The server's passes, so a loop that has stopped turning is one
        // glance away instead of an afternoon. Every other server-sourced
        // number is a *last received* value: they all sit perfectly still
        // when the server is dead, which is indistinguishable from a server
        // with nothing to do. This one is not.
        //
        // Counted as the selections that *arrived* — every pass ends in one —
        // rather than off the server's own counter: a server in a browser's
        // worker keeps its counters in the worker's memory, where the page
        // would read zero for ever and cry wolf.
        let traversals = self
            .active
            .as_ref()
            .map_or(0, |active| active.pump.selects_seen());
        let moved = (cam.altitude() - self.watch.last_altitude.unwrap_or(f64::MIN)).abs() > 1.0;
        if moved && traversals == self.watch.last_traversals {
            self.watch.silent_passes += 1;
            if self.watch.silent_passes >= 3 {
                tracing::error!(
                    traversals,
                    seconds = self.watch.silent_passes,
                    "THE GEOMETRY SERVER HAS STOPPED: the camera is moving and no \
                         traversal has run"
                );
            }
        } else {
            self.watch.silent_passes = 0;
        }
        self.watch.last_traversals = traversals;
        self.watch.last_altitude = Some(cam.altitude());
    }
}

/// The view's parameters for the shader: the ambient term, the diagnostic
/// view, and the tiles' outlines over the real picture when the levels are
/// written on the tiles without a level view (`tuile://view?labels=on`) —
/// the imagery stays, the edges and the labels go over it. The level views
/// draw their own edges, over their own colours.
///
/// With the lighting off (`crate::lighting`), the real picture is the one
/// the unlit view draws — the imagery as sampled, the shader's lit path and
/// its march through the air never run. The other views are unchanged.
pub(super) fn view_params(
    diagnostic: usize,
    lighting: crate::lighting::Lighting,
    labels: bool,
) -> [f32; 4] {
    let outlines = labels && !super::tile_labels::WITH_LEVEL_VIEWS.contains(&diagnostic);
    tuile_wgpu::ground_params(lighting, diagnostic, outlines)
}

/// The budget's signals in one clause of the status line: what the GPU holds
/// against what the budget trims it to, how many loads are in flight, the
/// relaxation, and whether the view has converged — the numbers the overlay
/// shows, read from the same published snapshot as the metrics endpoint.
///
/// The target is the configured one: the ground's pool (terrain and imagery
/// together) and the other classes' own. The pool's members' effective
/// targets are each what the pool leaves the other — their sum moves with
/// what is held and says nothing about the room left.
struct BudgetLine(Option<tuile_core::budget::BudgetSignals>, u64, u64);

impl BudgetLine {
    fn of(
        signals: Option<&tuile_core::budget::BudgetSignals>,
        config: &tuile_core::budget::BudgetConfig,
    ) -> Self {
        let pool = &config.pool;
        let others: u64 = config
            .target
            .iter()
            .filter(|(c, _)| !pool.members[*c])
            .map(|(_, t)| t.0)
            .sum();
        let total: u64 = config
            .hard_limit
            .iter()
            .filter(|(c, _)| !pool.members[*c])
            .map(|(_, h)| h.0)
            .sum::<u64>()
            + pool.hard_limit.0;
        Self(signals.cloned(), pool.target.0 + others, total)
    }
}

impl fmt::Display for BudgetLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(s) = &self.0 else {
            return f.write_str("budget: not yet");
        };
        let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
        let held: u64 = s.bytes.iter().map(|(_, [d, t])| d + t).sum();
        let flight: u32 = s.in_flight.iter().map(|(_, n)| n).sum();
        let evicted: u64 = s
            .evictions_total
            .iter()
            .map(|(_, e)| e.iter().sum::<u64>())
            .sum();
        let failed: u64 = s
            .failures_total
            .iter()
            .map(|(_, f)| f.iter().sum::<u64>())
            .sum();
        write!(
            f,
            "budget {:.0}/{:.0} MiB (hard {:.0}), {} in flight + {} local, {} evicted, \
             {} timed out, {} failed, scale {:.2}, {}, spec {}{}, {} under need",
            mib(held),
            mib(self.1),
            mib(self.2),
            flight,
            s.local_reads,
            evicted,
            s.cancels_total[1],
            failed,
            f64::from(s.sse_scale_milli) / 1000.0,
            if s.converged { "converged" } else { "settling" },
            s.spec.label(),
            if s.spec_overridden {
                " (diagnostic)"
            } else {
                ""
            },
            s.under_need_tiles[0] + s.under_need_tiles[1],
        )
    }
}

/// Whether a tile of the ground lies wholly under a surface drawn in its
/// place, by their spheres: its own within that one's.
fn stands_under((centre, radius): (glam::DVec3, f64), standing: &[(glam::DVec3, f64)]) -> bool {
    standing
        .iter()
        .any(|(c, r)| centre.distance(*c) + radius <= *r)
}

/// Whether every selected tile was drawn by *something*.
///
/// A named pair rather than two string literals inside a `format!`, because the
/// distinction is the most important one the status line makes and the two
/// spellings have to stay in step: this is the difference between ground that is
/// merely soft and ground that is **black**, which is the one output
/// `CLAUDE.md` forbids. Shouted in capitals for the same reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Complete,
    Holes,
}

impl Coverage {
    fn of(resolution: tuile_wgpu::Resolution) -> Self {
        if resolution.lost == 0 {
            Self::Complete
        } else {
            Self::Holes
        }
    }
}

impl fmt::Display for Coverage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Complete => "complete",
            Self::Holes => "HOLES",
        })
    }
}

/// Whether the ground is drawn at the detail the traversal asked for.
///
/// Distinct from [`Coverage`] and often confused with it: a coarse tile standing
/// in for a finer one is *soft*, which is a normal state during streaming, while
/// a tile with nothing on its ancestor chain is a hole. Reporting them in one
/// word is how a session that is merely loading gets read as one that is broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sharpness {
    Sharp,
    Coarse(usize),
}

impl Sharpness {
    fn of(resolution: tuile_wgpu::Resolution) -> Self {
        if resolution.coarser == 0 {
            Self::Sharp
        } else {
            Self::Coarse(resolution.coarser)
        }
    }
}

impl fmt::Display for Sharpness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sharp => f.write_str("sharp"),
            Self::Coarse(n) => write!(f, "{n} tiles still coarse"),
        }
    }
}

/// What the 2-D overlays are made of, as one number: the frame's size, the
/// triangles, each text's mask, place and colour, and the budget panel's
/// layer on top. Two equal digests are the same overlays, to the bit.
fn overlays_digest(
    size: (u32, u32),
    mesh: &[OverlayVertex],
    masks: &[tuile_wgpu::OverlayMask<'_>],
    top_mesh: &[tuile_ui::Vertex],
    top_labels: &[tuile_ui::Label],
) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = foldhash::fast::FixedState::with_seed(0x7c0f_f1ce).build_hasher();
    let floats = |h: &mut foldhash::fast::FoldHasher<'_>, values: &[f32]| {
        for v in values {
            h.write_u32(v.to_bits());
        }
    };
    h.write_u32(size.0);
    h.write_u32(size.1);
    h.write_usize(mesh.len());
    h.write(bytemuck::cast_slice(mesh));
    h.write_usize(masks.len());
    for m in masks {
        h.write_u32(m.width);
        h.write_u32(m.height);
        h.write(m.coverage);
        floats(&mut h, &m.position);
        floats(&mut h, &m.color);
    }
    h.write_usize(top_mesh.len());
    for v in top_mesh {
        floats(&mut h, &v.position);
        floats(&mut h, &v.color);
    }
    h.write_usize(top_labels.len());
    for l in top_labels {
        h.write_u32(l.mask.width);
        h.write_u32(l.mask.height);
        h.write(&l.mask.coverage);
        floats(&mut h, &l.position);
        floats(&mut h, &l.color);
    }
    h.finish()
}

/// Unit rays that bound what `camera` sees at `aspect`: its four corners,
/// the middles of its four edges, and its centre — what the sun's map is
/// fitted within ([`tuile_wgpu::SunView::fitted`]), the film's
/// `bounding_rays`.
fn camera_rays(camera: &tuile_camera::GlobeCamera, aspect: f32) -> [glam::Vec3; 9] {
    let fwd = camera.direction.normalize().as_vec3();
    let right = camera.right().as_vec3();
    let up = right.cross(fwd).normalize();
    let tan_y = (camera.fovy as f32 * 0.5).tan();
    let tan_x = tan_y * aspect;
    let mut rays = [glam::Vec3::ZERO; 9];
    for (ray, at) in rays.iter_mut().zip(0..9) {
        let (x, y) = ((at % 3) as f32 - 1.0, (at / 3) as f32 - 1.0);
        *ray = (fwd + x * tan_x * right + y * tan_y * up).normalize();
    }
    rays
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::Lighting;

    /// **The lighting off draws the real picture unlit**: the view the
    /// shader is told is the unlit one, the imagery as sampled; on, it is
    /// the real picture, lit. Every diagnostic view is drawn as asked
    /// either way.
    #[test]
    fn the_lighting_off_draws_the_real_picture_unlit() {
        // The unlit view's index among the diagnostics: what the shader
        // draws for the real picture when the lighting is off.
        const UNLIT: usize = tuile_wgpu::VIEW_UNLIT;
        assert_eq!(super::super::DIAGNOSTICS[UNLIT].0, "unlit");
        assert_eq!(view_params(0, Lighting::Off, false)[1], UNLIT as f32);
        assert_eq!(view_params(0, Lighting::On, false)[1], 0.0);
        // The viewers' default.
        assert_eq!(view_params(0, Lighting::default(), false)[1], UNLIT as f32);
        for view in 1..super::super::DIAGNOSTICS.len() {
            for lighting in [Lighting::Off, Lighting::On] {
                assert_eq!(view_params(view, lighting, false)[1], view as f32);
            }
        }
    }

    /// Ground under a surface drawn in its place casts nothing: it is not
    /// seen. Ground beside it, and ground wider than it, still does.
    #[test]
    fn ground_under_a_surface_drawn_in_its_place_casts_no_shadow() {
        let at = |x: f64| glam::DVec3::new(x, 0.0, 0.0);
        let surface = [(at(0.0), 120.0), (at(125.0), 120.0)];
        assert!(stands_under((at(10.0), 90.0), &surface));
        assert!(stands_under((at(140.0), 90.0), &surface));
        assert!(!stands_under((at(60.0), 90.0), &surface));
        assert!(!stands_under((at(400.0), 90.0), &surface));
        assert!(!stands_under((at(0.0), 900.0), &surface));
        assert!(!stands_under((at(0.0), 90.0), &[]));
    }
}
