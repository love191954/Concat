// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors
//! The monitor, playback and the preview axis.

use super::*;

/// How many titles a change in flight paints on the window's thread: the
/// one being changed, or the few a batch edit touches. More than that are
/// a timeline not painted yet, and wait for the painter's thread.
const LIVE_AT_ONCE: usize = 4;

/// The preview transport's speeds, in the order the monitor's picker lists
/// them: real time, then the fast-forward ones for skimming footage and
/// the timeline. The index into this is what the window holds.
pub(crate) const PLAY_RATES: [f32; 5] = [1.0, 2.0, 4.0, 6.0, 8.0];

/// The reverse transport's arithmetic, kept apart from the window timer so
/// its behaviour over real callback gaps can be tested with a controlled
/// clock. `shown` names the last timeline frame sent for a picture; moving
/// the playhead while that frame stays the same is not skipped.
#[derive(Debug)]
struct ReverseClock {
    /// Accumulated in f64: subtracting small f32 callback gaps at hour-long
    /// timestamps loses up to ~0.5 ms per tick, which drifts by seconds over
    /// a ten-second reverse walk (TEST-07).
    position: f64,
    /// Exact f32 value last written to the studio playhead. A seek is detected
    /// against this value, never an epsilon around `position()`: at 7200 s one
    /// f32 ULP is ~0.49 ms, larger than the old 0.1 ms tolerance, so the
    /// display writeback would otherwise look like a seek on every tick.
    display: f32,
    shown: Option<i64>,
}

/// One reverse transport step: the display position to write to the studio,
/// the floor frame the monitor will request at that position, whether that
/// frame needs publishing, and whether the walk reached zero.
#[derive(Debug, Clone, Copy)]
struct ReverseTick {
    position: f32,
    #[cfg(test)]
    frame: i64,
    changed: bool,
    at_zero: bool,
}

impl ReverseClock {
    fn new(position: f32) -> Self {
        let p = position.max(0.0);
        Self {
            position: f64::from(p),
            display: p,
            shown: None,
        }
    }

    #[cfg(test)]
    fn position(&self) -> f32 {
        self.position as f32
    }

    #[cfg(test)]
    fn position_secs(&self) -> f64 {
        self.position
    }

    fn rebase(&mut self, position: f32) {
        let p = position.max(0.0);
        self.position = f64::from(p);
        self.display = p;
        self.shown = None;
    }

    /// Restarts the walk only when the studio playhead is no longer the
    /// exact value this clock wrote. The f32 display rounding of a long
    /// timeline therefore never triggers a per-tick rebase.
    fn follow_seek(&mut self, playhead: f32) -> bool {
        if playhead != self.display {
            self.rebase(playhead);
            true
        } else {
            false
        }
    }

    /// Advances by one callback gap. The gap is capped at 100 ms like the
    /// original timer, so a stalled window does not jump several seconds of
    /// reverse playback at once. Returns the live position and whether the
    /// displayed frame changed (and therefore needs a preview publish).
    #[cfg(test)]
    fn advance(
        &mut self,
        elapsed: std::time::Duration,
        rate: f32,
        fps: f64,
        end: f32,
    ) -> (f32, bool) {
        let tick = self.advance_tick(elapsed, rate, fps, end);
        (tick.position, tick.changed)
    }

    fn advance_tick(
        &mut self,
        elapsed: std::time::Duration,
        rate: f32,
        fps: f64,
        end: f32,
    ) -> ReverseTick {
        let elapsed = elapsed.as_secs_f64().clamp(0.0, 0.1);
        let raw = (self.position - elapsed * f64::from(rate.max(0.0))).max(0.0);
        // Snap sub-nanosecond residue (for example 20 s minus 1250 * 16 ms)
        // to zero so reaching zero pauses on that callback, not a tick later.
        let next = if raw <= 1e-9 { 0.0 } else { raw };
        let display = next.min(f64::from(end.max(0.0))) as f32;
        // The preview is addressed with the f32 playhead, so compute the
        // published frame from that same display value.
        let frame = (f64::from(display) * fps + 1e-6).floor() as i64;
        let interior = next > 0.0 && next < f64::from(end);
        let changed = !interior || self.shown != Some(frame);
        // The live position advances on every callback; `shown` only gates
        // publishing a new picture. Committing the position solely when the
        // frame changes loses the elapsed time in between and freezes J.
        self.position = next;
        self.display = display;
        if changed {
            self.shown = Some(frame);
        }
        ReverseTick {
            position: display,
            #[cfg(test)]
            frame,
            changed,
            at_zero: next <= 0.0,
        }
    }
}

/// The production reverse step: reconcile an external seek, advance the
/// clock, and write the display position into the studio playhead. The timer
/// and the TEST-07 controlled-time tests both call this function.
fn reverse_tick(
    clock: &mut ReverseClock,
    playhead: &mut f32,
    elapsed: std::time::Duration,
    rate: f32,
    fps: f64,
    end: f32,
) -> ReverseTick {
    clock.follow_seek(*playhead);
    let tick = clock.advance_tick(elapsed, rate, fps, end);
    *playhead = tick.position;
    tick
}

impl Studio {
    // ── the monitor ──

    /// Asks the monitor for the frame at the playhead; see
    /// `MonitorPane`.
    pub fn request_preview(&mut self) {
        if !self.playing && matches!(self.gesture, Gesture::Trim { stretch: true, .. }) {
            self.trim_compare_on = false;
            return;
        }
        self.refresh_trim_compare();
        self.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Request,
        ));
    }

    /// Trim compare: while paused within a frame and a half of a cut on the
    /// main track, renders the frame just before and just after that cut at
    /// thumbnail size and publishes them over the monitor. Q/W, roll and
    /// ordinary trims all leave the playhead on the cut, so the two sides
    /// are there to compare without a second monitor. Playback and a source
    /// preview hide the cards.
    fn refresh_trim_compare(&mut self) {
        if self.playing || self.shuttle_reverse || self.source.is_some() || self.session.is_none() {
            if self.trim_compare_on {
                self.trim_compare_on = false;
            }
            return;
        }
        let Some(cut) = self.nearest_main_cut() else {
            self.trim_compare_on = false;
            return;
        };
        let Some(times) = trim_compare_frames(
            doc_view::frame_rate(self.doc()),
            cut,
            doc_view::duration(self.doc()),
        ) else {
            self.trim_compare_on = false;
            return;
        };
        let Some((clips, settings)) = self.preview_clips() else {
            self.trim_compare_on = false;
            return;
        };
        let left = self.trim_compare_frame(times.left_time, &clips, &settings);
        let right = self.trim_compare_frame(times.right_time, &clips, &settings);
        match (left, right) {
            (Some(left), Some(right)) => {
                self.trim_compare_left = left;
                self.trim_compare_right = right;
                self.trim_compare_on = true;
            }
            _ => self.trim_compare_on = false,
        }
    }

    /// The cut on the main track closest to the playhead, when one is within
    /// a frame and a half: a boundary between two clips or between a clip
    /// and a gap.
    fn nearest_main_cut(&self) -> Option<concat_doc::Tick> {
        let doc = self.doc();
        let main = tracks::main_lane(doc)?;
        let fps = doc_view::rate(doc).max(1.0);
        let at = f64::from(self.playhead);
        let mut edges: Vec<concat_doc::Tick> = doc_view::on_lane(doc, main)
            .flat_map(|(_, clip)| [clip.start, doc_view::end(clip)])
            .collect();
        edges.sort_unstable();
        edges.dedup();
        edges
            .into_iter()
            .map(|edge| (edge, (doc_view::secs(edge) - at).abs()))
            .filter(|(_, distance)| *distance <= 1.5 / fps)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(edge, _)| edge)
    }

    fn trim_compare_frame(
        &self,
        time: f64,
        clips: &std::sync::Arc<Vec<concat_export::ExportClip>>,
        settings: &model::Frame,
    ) -> Option<slint::Image> {
        let (out_w, out_h) = self.output_size();
        if out_w == 0 || out_h == 0 {
            return None;
        }
        let width = 320u32;
        let height =
            ((width as f64 * f64::from(out_h) / f64::from(out_w)).round() as u32).clamp(2, 720);
        let spec = concat_host::preview::FrameSpec {
            time,
            width,
            height,
            moving: false,
            proxy: true,
            color_space: concat_export::ColorSpace::of(&settings.color),
            canvas: [
                settings.canvas.r,
                settings.canvas.g,
                settings.canvas.b,
                settings.canvas.a,
            ],
            nearest: false,
        };
        let (bytes, _) = self
            .host
            .monitor
            .frame_pixels(std::sync::Arc::clone(clips), settings, spec)
            .ok()?;
        let buffer =
            slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&bytes, width, height);
        Some(slint::Image::from_rgba8(buffer))
    }

    /// What the monitor draws at the playhead: the document flattened with
    /// its titles, plus the frame's own additions - a look being shown, a
    /// cutout being painted - and the frame they are drawn to. None without
    /// a project.
    pub fn preview_clips(
        &mut self,
    ) -> Option<(std::sync::Arc<Vec<concat_export::ExportClip>>, model::Frame)> {
        let session = self.session.as_ref()?;
        // A library file on the monitor: its clip alone, flattened once.
        if let Some(source) = self.source.as_ref() {
            return Some((std::sync::Arc::clone(&source.clips), session.frame()));
        }
        // The echo when there is one: a picture being dragged on the stage
        // is drawn where the pointer has it, not where the document last
        // had it. Same flattening the session does for itself, project
        // folder included: that is what names a cutout's masks, and
        // without it the monitor would show every cutout as shot.
        let project_dir = std::path::PathBuf::from(session.path());
        if let Some(trial) = self.active_trial()
            && let Some(clips) = trial.scratch_clips.clone()
        {
            return Some((clips, session.frame()));
        }
        let (width, height) = self.output_size();
        // The flattening is the document's, not the frame's: kept between
        // frames of an unchanged document and handed over by pointer, so
        // playback and scrubbing neither flatten nor plan again. A gesture
        // in flight - the echo - is not the document, and flattens fresh.
        let cached = self.echo.is_none()
            && self.speech_preview.is_none()
            && self
                .flat
                .as_ref()
                .is_some_and(|(at, w, h, _)| *at == self.revision && *w == width && *h == height);
        let mut painted_all = true;
        let fresh = !cached;
        let clips = if cached {
            std::sync::Arc::clone(&self.flat.as_ref().expect("checked").3)
        } else {
            let mut clips = doc_view::flattened(self.doc(), Some(&project_dir));
            // Titles, painted to pictures and rejoined; see concat-host's
            // titles. Always at the output's own size, whatever the
            // monitor's quality: a title is painted once, the monitor
            // scales it like any picture, and Quarter, Half and Full share
            // one painting - where each quality, and each change in flight,
            // painted every caption again at its own size. Held in memory
            // as its words alone, and handed to the monitor once each.
            let (titles, complete) = if self.echo.is_some() || self.speech_preview.is_some() {
                // A change in flight: the title being changed is painted
                // on the spot, the rest are the paintings already held. A
                // timeline not painted yet is left to the painter below.
                self.host
                    .titles
                    .clips_live_within(self.doc(), width, height, LIVE_AT_ONCE)
            } else {
                // The titles painted already; the rest are painted on a
                // thread of their own and the frame asked for again when
                // they are in. A transcribed interview is hundreds of
                // captions, and painting them here held the window.
                self.host.titles.ready_live(self.doc(), width, height)
            };
            for title in titles {
                self.title_blocks
                    .insert(title.clip_id.to_string(), (title.block, title.offset));
                if let Some(held) = title.held {
                    self.host
                        .monitor
                        .hold_sparse(std::path::Path::new(&title.clip.path), held);
                }
                clips.push(title.clip);
            }
            painted_all = complete;
            let clips = std::sync::Arc::new(clips);
            // Kept only once every title is in it, so the frame after the
            // painter is done flattens again and finds them.
            if self.echo.is_none() && self.speech_preview.is_none() && painted_all {
                self.flat = Some((self.revision, width, height, std::sync::Arc::clone(&clips)));
            }
            clips
        };
        // The frame's own additions - a look being shown, a cutout being
        // painted - go on a copy, so the kept list stays the document's.
        let mut own: Option<Vec<concat_export::ExportClip>> = None;
        // The look being shown before it is laid down goes into this
        // frame only, as the layer it would be: over every track, the
        // whole way along, at full strength. The timeline is as it was.
        if let Some(filter_id) = self.audition.clone() {
            let effects = vec![concat_effects::AppliedFilter::new(filter_id)];
            let track = clips
                .iter()
                .map(|flat| flat.track)
                .max()
                .map_or(0, |top| top + 1);
            own.get_or_insert_with(|| (*clips).clone())
                .push(concat_export::ExportClip {
                    muted: true,
                    volume: 0.0,
                    effects,
                    has_audio: Some(false),
                    ..concat_export::ExportClip::blank(
                        concat_export::ClipKind::Layer,
                        0.0,
                        f64::from(self.duration()).max(1.0),
                        track,
                    )
                });
        }
        // While the brushes are out, the clip being painted is drawn with
        // its cutout tinted over the whole picture rather than cut, so a
        // stroke shows what it grabbed against what it left.
        if self.painting
            && let Some(target) = self.paint_target()
            && let Some(media) = doc_view::media_of(self.doc(), target)
        {
            let (path, start) = (media.path.clone(), doc_view::start_s(target));
            if let Some(flat) = own
                .get_or_insert_with(|| (*clips).clone())
                .iter_mut()
                .find(|flat| flat.path == path && (flat.start - start).abs() < 1e-6)
            {
                flat.highlighted = true;
            }
        }
        let clips = own.map(std::sync::Arc::new).unwrap_or(clips);
        let settings = session.frame();
        // Only a settled document is pre-rendered: a gesture in flight,
        // an audition or a painting brush is a picture for this frame
        // alone and must never reach the disk cache.
        if fresh
            && painted_all
            && self.echo.is_none()
            && self.speech_preview.is_none()
            && self.audition.is_none()
            && !self.painting
            && self.source.is_none()
        {
            self.sync_render_cache(&project_dir, &clips, &settings);
        }
        if !painted_all {
            self.paint_titles(width, height);
        }
        Some((clips, settings))
    }

    /// Tells the background renderer what the settled document needs. A
    /// document with heavy stretches submits a job; one that needs no
    /// pre-render, or is not SDR, stops any earlier one.
    fn sync_render_cache(
        &mut self,
        project: &std::path::Path,
        clips: &std::sync::Arc<Vec<concat_export::ExportClip>>,
        settings: &model::Frame,
    ) {
        if !self.prefs.scrub_copies()
            || concat_export::ColorSpace::of(&settings.color) != concat_export::ColorSpace::Sdr
        {
            self.render_cache.stop();
            self.render_cache_key = None;
            return;
        }
        let Some(rate) = concat_core::FrameRate::checked(
            i64::from(settings.rate.num()),
            i64::from(settings.rate.den()),
        ) else {
            return;
        };
        let fps = f64::from(settings.rate.num()) / f64::from(settings.rate.den().max(1));
        if fps <= 0.0 {
            return;
        }
        let duration = f64::from(self.duration());
        let (width, height) = self.output_size();
        // A frame of an unchanged document submits nothing: the flattened
        // clips are kept between frames, so this is called only when the
        // revision or the size moved. What is worth rendering, and the key
        // each chunk is named by, is worked out on the worker - the
        // window's thread hands over the clips and is done.
        let key = (self.revision, width, height);
        if self.render_cache_key == Some(key) {
            return;
        }
        let (cache_width, cache_height) = concat_host::render_cache::cache_size_for(width, height);
        self.render_cache_key = Some(key);
        self.render_cache.submit(concat_host::render_cache::Job {
            project: project.to_path_buf(),
            clips: std::sync::Arc::clone(clips),
            settings: settings.clone(),
            rate,
            fps,
            duration,
            cache_width,
            cache_height,
            color_space: concat_export::ColorSpace::Sdr,
            canvas: [
                settings.canvas.r,
                settings.canvas.g,
                settings.canvas.b,
                settings.canvas.a,
            ],
            // The chunk under the playhead is built first, and the rest
            // outward from it: the stretch being looked at is the one that
            // has to be ready soonest.
            playhead: f64::from(self.preview_time()),
        });
    }

    /// Writes the background render's progress to the preview bar. Called on
    /// a timer, and after a document settles, so the readout advances while
    /// chunks are built and goes when none are needed.
    pub fn publish_render_status(&self, app: &App) {
        let report = self.render_cache.report();
        let editor = app.global::<crate::Editor>();
        editor.set_render_active(report.building);
        let text = if report.is_empty() {
            String::new()
        } else if report.building {
            let percent = (report.progress * 100.0).round() as u32;
            crate::i18n::tf("previewPane.renderBuilding", &[&percent])
        } else {
            crate::i18n::tf("previewPane.renderReady", &[&report.ready, &report.total])
        };
        editor.set_render_status(text.into());
    }

    /// The finished render chunk at `time`, when one is ready for this
    /// preview size and the document did not change under it.
    pub fn render_cache_hit(
        &self,
        time: f64,
        preview_width: u32,
        preview_height: u32,
    ) -> Option<concat_host::render_cache::Hit> {
        if self.source.is_some()
            || self.echo.is_some()
            || self.speech_preview.is_some()
            || self.audition.is_some()
            || self.painting
            || !self.prefs.scrub_copies()
        {
            return None;
        }
        self.render_cache.hit(time, preview_width, preview_height)
    }

    /// The finished chunk after the one covering `time`, when it is ready:
    /// what playback decodes ahead into while the chunk under the playhead
    /// is on screen. A chunk's own clip list ends where the chunk ends, so
    /// nothing else asks for what lies past it.
    pub fn render_cache_next_hit(
        &self,
        time: f64,
        preview_width: u32,
        preview_height: u32,
    ) -> Option<concat_host::render_cache::Hit> {
        if self.source.is_some()
            || self.echo.is_some()
            || self.speech_preview.is_some()
            || self.audition.is_some()
            || self.painting
            || !self.prefs.scrub_copies()
        {
            return None;
        }
        self.render_cache
            .next_hit(time, preview_width, preview_height)
    }

    /// Paints the titles the monitor does not have yet, at `width` by
    /// `height`, on every core and off the window's thread, and asks for
    /// the frame again when they are done. One run at a time: a frame asked
    /// for meanwhile shows what is painted and leaves the run to finish.
    fn paint_titles(&mut self, width: u32, height: u32) {
        // Once a document revision and size: a title that will not paint
        // stays missing, and must not send the painter round again for
        // every frame after.
        let attempt = (self.revision, width, height);
        if self.titles_painting || self.titles_tried == Some(attempt) {
            return;
        }
        self.titles_painting = true;
        self.titles_tried = Some(attempt);
        let titles = std::sync::Arc::clone(&self.host.titles);
        let project = Doc::clone(self.doc());
        crate::host::spawn_in_project_publishing(
            move || {
                titles.paint_live_all(&project, width, height);
            },
            |studio, _, _, ()| {
                studio.titles_painting = false;
                studio.flat = None;
                studio.request_preview();
            },
            |_, _, _| {},
        );
    }

    // ── playback ──

    pub fn play_toggle(&mut self) {
        // A voiceover take owns the transport while it runs: Space, the
        // monitor's button and the keymap's play pause or resume the take
        // and the picture together, never the picture alone.
        if let Some(msg) = self.voiceover.on_play() {
            self.handle(crate::panes::Msg::Voiceover(msg));
            return;
        }
        // The monitor's play button and Space play what it shows.
        if self.source.is_some() {
            self.source_toggle();
            return;
        }
        if self.playing {
            self.pause();
            return;
        }
        if self.session.is_none() {
            return;
        }
        // Playing from the tail would sit there doing nothing, so the
        // button rewinds first - what every editor does.
        if self.playhead >= self.duration() {
            self.playhead = 0.0;
        }
        // The transport owns the monitor from here; a frame from under a
        // pointer that happens to be over the lanes must not stay on it.
        self.end_hover();
        self.shuttle_reverse = false;
        self.rate_tip.clear();
        self.playing = true;
        self.host.playback.set_rate(self.play_rate);
        log::debug!("playback: playing from {:.3}s", self.playhead);
        self.host.playback.play(f64::from(self.playhead));
        self.wake_meters();
        self.start_transport();
    }

    /// J: play backwards, and each press while reversing steps the pace up
    /// through [`PLAY_RATES`]. Pressed while moving forward it turns the
    /// transport around from where the playhead stands.
    pub fn shuttle_backward(&mut self) {
        if self.session.is_none() || self.source.is_some() || self.on_start {
            return;
        }
        if self.playing && self.shuttle_reverse {
            let next = (self.play_rate_index() + 1).min(PLAY_RATES.len() - 1);
            self.play_rate = PLAY_RATES[next];
            self.rate_tip = shuttle_tip(false, self.play_rate);
            log::debug!(
                "shuttle: reverse {:.1}x at {:.3}s",
                self.play_rate,
                self.playhead
            );
            return;
        }
        if self.playhead <= 0.0 && !self.playing {
            return;
        }
        self.pause();
        self.end_hover();
        self.play_rate = 1.0;
        self.shuttle_reverse = true;
        self.playing = true;
        self.rate_tip = shuttle_tip(false, self.play_rate);
        log::debug!("shuttle: reverse 1.0x from {:.3}s", self.playhead);
        self.wake_meters();
        self.start_transport();
    }

    /// L: play forwards, and each press while rolling forwards steps the
    /// pace up through [`PLAY_RATES`]. Pressed while reversing it starts
    /// forwards again from where the playhead stands, at real time.
    pub fn shuttle_forward(&mut self) {
        if self.session.is_none() || self.source.is_some() || self.on_start {
            return;
        }
        if self.playing && !self.shuttle_reverse {
            let next = (self.play_rate_index() + 1).min(PLAY_RATES.len() - 1);
            self.play_rate = PLAY_RATES[next];
            self.host.playback.set_rate(self.play_rate);
            self.rate_tip = shuttle_tip(true, self.play_rate);
            return;
        }
        self.pause();
        self.end_hover();
        self.play_rate = 1.0;
        self.shuttle_reverse = false;
        if self.playhead >= self.duration() {
            self.playhead = 0.0;
        }
        self.playing = true;
        self.host.playback.set_rate(self.play_rate);
        self.host.playback.play(f64::from(self.playhead));
        self.rate_tip = shuttle_tip(true, self.play_rate);
        log::debug!(
            "shuttle: forward {:.1}x from {:.3}s",
            self.play_rate,
            self.playhead
        );
        self.wake_meters();
        self.start_transport();
    }

    /// K: stop shuttling and stay where the playhead is.
    pub fn shuttle_pause(&mut self) {
        if self.playing || self.shuttle_reverse || !self.rate_tip.is_empty() {
            let was_reverse = self.shuttle_reverse;
            self.pause();
            self.rate_tip.clear();
            // The reverse timer publishes the next frame at the live
            // playhead while it runs. K can land after that publish while a
            // requested frame is still in flight; once paused, replace the
            // last reverse picture with the exact frame under the stopped
            // playhead instead of leaving a one-frame neighbour on screen.
            if was_reverse {
                self.request_preview();
            }
        }
    }

    fn start_transport(&mut self) {
        // The clock is the audio device's. This looks at it far more often
        // than any timeline's frame rate and acts only when the frame under
        // it changes, so each frame is asked for within a few milliseconds of
        // its time instead of whenever a fixed 30 Hz beat next comes round -
        // which at 24, 25 or 60 fps is unevenly late, and reads as judder.
        let mut shown: Option<i64> = None;
        let mut reverse_clock: Option<ReverseClock> = None;
        let mut last = std::time::Instant::now();
        self.transport.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(2),
            move || {
                crate::host::Shell::with(|shell, app| {
                    let lanes = {
                        let mut studio = shell.studio.borrow_mut();
                        let end = studio.duration();
                        let now = std::time::Instant::now();
                        let elapsed = now.duration_since(last);
                        last = now;
                        if studio.shuttle_reverse {
                            // The engine decodes forwards only, so backing up is
                            // the transport timer walking the playhead back while
                            // the audio device stays paused.
                            let clock = reverse_clock
                                .get_or_insert_with(|| ReverseClock::new(studio.playhead));
                            let fps = doc_view::rate(studio.doc());
                            let rate = studio.play_rate;
                            // TEST-07: f64 accumulation and exact display seek
                            // detection; see ReverseClock and reverse_tick.
                            let tick =
                                reverse_tick(clock, &mut studio.playhead, elapsed, rate, fps, end);
                            if !tick.changed {
                                // Same picture: do not publish a frame, but the
                                // live playhead (written by reverse_tick) still
                                // advanced for K/pause.
                                None
                            } else {
                                if tick.at_zero {
                                    studio.playhead = 0.0;
                                    studio.host.playback.seek(0.0);
                                    studio.pause();
                                }
                                follow_playhead(&mut studio);
                                // Always ask for the frame at the live playhead.
                                // At zero the last reverse tick may still have
                                // shown frame 1; stopping must put frame 0 on
                                // screen, not leave that stale neighbour behind.
                                studio.request_preview();
                                // TEST-05: during normal playback the arriving frame
                                // publishes the lanes together with the picture (see
                                // `host::spawn_frame`), so the playhead still advances
                                // with every shown frame but the window paints once.
                                // Shuttle reverse and the pause-at-end tick publish here.
                                Some(studio.playing && !studio.shuttle_reverse)
                            }
                        } else {
                            reverse_clock = None;
                            let position = studio.host.playback.position_now() as f32;
                            let fps = doc_view::rate(studio.doc());
                            let frame = (f64::from(position) * fps + 1e-6).floor() as i64;
                            if position > 0.0 && position < end && shown == Some(frame) {
                                None
                            } else {
                                shown = Some(frame);
                                studio.playhead = position.min(end);
                                follow_playhead(&mut studio);
                                if position >= end {
                                    studio.pause();
                                } else {
                                    studio.request_preview();
                                }
                                Some(studio.playing && !studio.shuttle_reverse)
                            }
                        }
                    };
                    if let Some(defer_lanes) = lanes {
                        if !defer_lanes {
                            shell.studio.borrow().publish_lanes(&app, &shell.models);
                        }
                    }
                });
            },
        );
    }

    /// The preview speed the monitor's picker shows: the index of the
    /// current rate in [`PLAY_RATES`].
    pub fn play_rate_index(&self) -> usize {
        PLAY_RATES
            .iter()
            .position(|rate| (rate - self.play_rate).abs() < 1e-6)
            .unwrap_or(0)
    }

    /// The monitor's speed picker: 0 is real time, then 2x, 4x, 6x and 8x.
    /// A playback already rolling keeps going from where it stands, at the
    /// new speed; the timeline and the source preview share the setting.
    pub fn set_play_rate_index(&mut self, index: usize) {
        let rate = PLAY_RATES.get(index).copied().unwrap_or(1.0);
        self.set_play_rate(rate);
    }

    /// Sets the preview's playback speed; see [`PLAY_RATES`]. The engine's
    /// clock and samples run at this rate from now on.
    pub fn set_play_rate(&mut self, rate: f32) {
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        self.play_rate = rate;
        self.host.playback.set_rate(rate);
    }

    pub fn pause(&mut self) {
        // The picture stopped from anywhere - a seek, a step, an edit -
        // stops the take with it. The panel's own pause comes through here
        // with the pane taken out of the studio, so it is not sent back.
        let at_end = self.playhead >= self.duration();
        if let Some(msg) = self.voiceover.on_pause(at_end) {
            self.handle(crate::panes::Msg::Voiceover(msg));
            return;
        }
        if self.playing {
            log::debug!("playback: paused at {:.3}s", self.playhead);
        }
        let was_playing = self.playing;
        if self.shuttle_reverse {
            self.rate_tip.clear();
        }
        self.shuttle_reverse = false;
        self.playing = false;
        self.transport.stop();
        self.host.playback.pause();
        // The textures playback streamed through are let go once it stops.
        if was_playing {
            self.host.monitor.shrink();
        }
    }

    /// Moves the playhead, the transport with it, and asks for the frame.
    /// Never before zero; past the end of the content only when Settings
    /// lets it, which is the default, so the ruler can be clicked beyond the
    /// last clip and something placed at the playhead there.
    pub fn seek(&mut self, seconds: f32) {
        // The playhead belongs to a voiceover take until it stops: moved
        // under it, the words would land away from the frames they were
        // spoken to.
        if let Some(first) = self.voiceover.on_seek() {
            if first {
                self.notify(&t("voiceover.playheadHeld"), false);
            }
            return;
        }
        // The timeline was clicked: it has the monitor back.
        self.close_source();
        // A ruler drag/click is a relocation, not a hover: an old hovered
        // second must never win over the new playhead, and any scratch audio
        // burst started by that hover is stopped at this new position.
        self.clear_hover();
        self.playhead = seconds.max(0.0);
        if self.prefs.playhead_stops_at_end {
            self.playhead = self.playhead.min(self.duration().max(0.0));
        }
        self.host.playback.seek(f64::from(self.playhead));
        log::debug!("seek: playhead {:.3}s", self.playhead);
        self.request_preview();
    }

    /// A scrub: the playhead goes to `seconds`, snapped as Settings says.
    pub fn scrub(&mut self, seconds: f32) {
        let seconds = self.playhead_snapped(seconds.max(0.0));
        self.seek(seconds);
    }

    /// A scrub from the timecode ruler: the playhead goes to `seconds` and
    /// the picture under it is picked, so a press of Q or W cuts where the
    /// person is looking without a click on the clip first.
    pub fn scrub_picking(&mut self, seconds: f32) {
        self.scrub(seconds);
        self.pick_at_playhead();
    }

    /// Picks the picture clip under the playhead: the main lane's first,
    /// else the topmost overlay lane's, among those not locked. Captions,
    /// sound and the layer kinds are left to their own selection. Nothing
    /// picture-like under the playhead leaves the selection as it was.
    pub fn pick_at_playhead(&mut self) {
        let at = doc_view::tick(f64::from(self.playhead));
        let layout = self.layout();
        let pick = [true, false].into_iter().find_map(|main_only| {
            layout
                .iter()
                .filter(|row| !main_only || row.main)
                .find_map(|row| {
                    if self.lane_locked(row.id) {
                        return None;
                    }
                    doc_view::on_lane(self.doc(), row.id)
                        .find(|(_, item)| {
                            matches!(
                                doc_view::kind(self.doc(), item),
                                doc_view::Kind::Video | doc_view::Kind::Image
                            ) && item.start <= at
                                && at < doc_view::end(item)
                        })
                        .map(|(id, _)| id.to_string())
                })
        });
        let Some(id) = pick else { return };
        if self.selection.iter().any(|held| held == &id) {
            return;
        }
        self.flush_commit();
        self.end_audition();
        self.transition_selected = None;
        self.select_group_at(&id);
    }

    // ── the preview axis ──

    /// The instant the monitor shows: the pointer's while it crosses the
    /// lanes with the preview axis on, else the playhead's.
    pub(crate) fn monitor_time(&self) -> f32 {
        self.active_trial()
            .map_or_else(|| self.preview_time(), |trial| trial.time)
    }

    pub(crate) fn active_trial(&self) -> Option<&crate::composer::Trial> {
        self.composer_trial.as_ref().filter(|trial| {
            !self.playing
                && !self.shuttle_reverse
                && self.source.is_none()
                && self.echo.is_none()
                && self.speech_preview.is_none()
                && self.selection.iter().any(|held| held == &trial.id)
        })
    }

    /// Loop a scratch preview (a transition or a spring) around `from..to`
    /// without editing the document: the commands are applied to a copy of
    /// the document and flattened once for the monitor.
    pub(crate) fn start_scratch_trial(
        &mut self,
        id: String,
        index: usize,
        commands: Vec<Command>,
        from: f32,
        to: f32,
    ) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        if self.playing
            || self.source.is_some()
            || self.echo.is_some()
            || self.speech_preview.is_some()
        {
            return false;
        }
        let Ok((doc, _)) = concat_doc::commands::made(&self.document, &Command::Batch { commands })
        else {
            return false;
        };
        let project_dir = std::path::PathBuf::from(session.path());
        let clips = std::sync::Arc::new(doc_view::flattened(&doc, Some(&project_dir)));
        let (from, to) = (from.max(0.0), to.max(from + 0.02));
        self.composer_trial = Some(crate::composer::Trial {
            id,
            index,
            began: std::time::Instant::now(),
            time: from,
            motion: None,
            scratch_clips: Some(clips),
            span: Some((from, to)),
        });
        self.composer_loop = true;
        self.composer_timeout.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(220),
            || {
                crate::host::Shell::with(|shell, _| {
                    shell.studio.borrow_mut().stop_composer_preview();
                });
            },
        );
        self.trim_compare_on = false;
        self.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Request,
        ));
        true
    }

    pub(crate) fn composer_preview_tick(&mut self) {
        if !self.composer_loop {
            return;
        }
        let (from, span) = {
            let Some(trial) = self.composer_trial.as_mut() else {
                return;
            };
            let Some((from, to)) = trial.span else { return };
            let span = (to - from).max(0.02);
            let elapsed = trial.began.elapsed().as_secs_f64();
            trial.time = from + elapsed.rem_euclid(f64::from(span)) as f32;
            (from, span)
        };
        let _ = (from, span);
        self.composer_timeout.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(220),
            || {
                crate::host::Shell::with(|shell, _| {
                    shell.studio.borrow_mut().stop_composer_preview();
                });
            },
        );
        self.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Request,
        ));
    }

    pub(crate) fn stop_composer_preview(&mut self) {
        if self.composer_trial.take().is_some() || self.composer_loop {
            self.composer_loop = false;
            self.composer_timeout.stop();
            self.request_preview();
        }
    }

    pub(crate) fn audition_combo(&mut self, index: i32) {
        if index < 0 {
            if self.composer_trial.take().is_some() {
                self.composer_timeout.stop();
                self.request_preview();
            }
            return;
        };
        if self.playing
            || self.shuttle_reverse
            || self.source.is_some()
            || self.echo.is_some()
            || self.speech_preview.is_some()
            || self.session.is_none()
        {
            return;
        }
        let Some(id) = self.sole_selection() else {
            return;
        };
        let Some(item) = self.clip(&id) else { return };
        let start = doc_view::start_s(item);
        let duration = doc_view::len_s(item);
        if !matches!(self.kind(item), Kind::Video | Kind::Image | Kind::Shape) {
            return;
        }
        let motion = if let Some(combo) = crate::composer::bank().get(index as usize) {
            combo.fit(duration)
        } else if let Some(m) = super::inspector::trial_motion(&item.picture.motion, index) {
            m
        } else {
            return;
        };
        let began = self
            .composer_trial
            .as_ref()
            .filter(|t| t.id == id && t.index == index as usize)
            .map_or_else(std::time::Instant::now, |t| t.began);
        self.composer_loop = false;
        self.composer_trial = Some(crate::composer::Trial {
            id,
            index: index as usize,
            began,
            time: if (1100..1200).contains(&index) {
                let span = duration.clamp(0.001, 2.);
                (start + duration - span + began.elapsed().as_secs_f64().rem_euclid(span)) as f32
            } else {
                crate::composer::trial_time(start, duration, began.elapsed().as_secs_f64())
            },
            motion: Some(motion),
            scratch_clips: None,
            span: None,
        });
        // A card can disappear during a page change without a pointer-leave event.
        self.composer_timeout.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(220),
            || {
                crate::host::Shell::with(|shell, _| {
                    shell.studio.borrow_mut().audition_combo(-1);
                });
            },
        );
        self.trim_compare_on = false;
        self.handle(crate::panes::Msg::Monitor(
            crate::panes::monitor::MonitorMsg::Request,
        ));
    }

    pub fn preview_time(&self) -> f32 {
        if let Some(source) = self.source.as_ref() {
            return source.time as f32;
        }
        self.hover.unwrap_or(self.playhead)
    }

    /// The pointer is over the lanes at `seconds`. Nothing while playing -
    /// the transport owns the monitor then - and nothing with the axis off.
    pub fn hover(&mut self, seconds: f32) {
        if !self.prefs.preview_axis || self.playing {
            return;
        }
        let seconds = seconds.max(0.0);
        if self.hover == Some(seconds) {
            return;
        }
        self.hover = Some(seconds);
        log::debug!("hover: preview at {:.3}s", seconds);
        if self.prefs.preview_axis_audio {
            // A burst of the sound under the pointer: the engine plays from
            // there and is stopped a beat later, then put back where the
            // playhead is, so the next Play starts where the cut says. Read
            // the playhead when the hush fires, never a captured old value:
            // a scrub or seek must not be dragged back by a late hover timer.
            self.host.playback.play(f64::from(seconds));
            self.hover_hush.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(120),
                move || {
                    crate::host::Shell::with(|shell, _| {
                        let studio = shell.studio.borrow();
                        if studio.hover.is_some() && !studio.playing {
                            studio.host.playback.pause();
                            studio.host.playback.seek(f64::from(studio.playhead));
                        }
                    });
                },
            );
        }
        self.request_preview();
    }

    /// Drops a hover preview and silences/restores any scratch audio burst
    /// without touching the playhead. Returns whether there was a hover.
    fn clear_hover(&mut self) -> bool {
        let had = self.hover.take().is_some();
        self.hover_hush.stop();
        if had {
            log::debug!("hover: cleared");
        }
        if had && !self.playing && !self.shuttle_reverse {
            self.host.playback.pause();
        }
        had
    }

    /// The pointer left the lanes, or the axis went off: the monitor is the
    /// playhead's again.
    pub fn end_hover(&mut self) {
        if self.clear_hover() {
            self.request_preview();
        }
    }
}

/// What the shuttle readout says: an arrow for the direction and the pace,
/// e.g. "◀ 2x" while backing up. The arrow keeps it readable beside the
/// monitor's own speed picker, which shows a magnitude alone.
fn shuttle_tip(forward: bool, rate: f32) -> String {
    let text = format!("{:.2}", rate.abs());
    let shown = text.trim_end_matches('0').trim_end_matches('.');
    format!("{} {shown}x", if forward { "▶" } else { "◀" })
}

/// The two timeline frames a trim compare shows for one cut: the last
/// frame of the left side (`k - 1`) and the first frame of the right (`k`),
/// on the sequence's frame grid, with the instants the previewer quantises
/// to those same frames. A cut at the project's start or end has no pair.
struct TrimCompareFrames {
    left: i64,
    right: i64,
    left_time: f64,
    right_time: f64,
}

fn trim_compare_frames(
    rate: concat_doc::Rate,
    cut: concat_doc::Tick,
    duration: concat_doc::Tick,
) -> Option<TrimCompareFrames> {
    let cut = rate.snap(cut, concat_doc::Snap::Nearest)?;
    let right = rate.frame_at(cut)?;
    if right <= 0 {
        return None;
    }
    let left = right - 1;
    let left_at = rate.frame_start(left)?;
    let right_at = rate.frame_start(right)?;
    if right_at >= duration {
        return None;
    }
    Some(TrimCompareFrames {
        left,
        right,
        left_time: doc_view::secs(left_at),
        right_time: doc_view::secs(right_at),
    })
}

/// The view follows: a playhead that runs off the right edge, or sits off
/// the left, pages the lanes to it, the way every editor keeps the cut in
/// view. Used by both directions of the transport.
fn follow_playhead(studio: &mut Studio) {
    if let Some((low, high)) = studio.lanes.published_span() {
        let screen = (high - low) / 3.0;
        let left = studio.lanes.scroll_left;
        if screen > 0.0 && (studio.playhead > left + screen * 0.95 || studio.playhead < left) {
            studio.lanes.scroll_left = (studio.playhead - screen * 0.05).max(0.0);
        }
    }
}

#[cfg(test)]
mod reverse_transport_tests {
    use super::{ReverseClock, reverse_tick};
    use std::time::Duration;

    const FPS: f64 = 30.0;
    const END: f32 = 60.0;

    fn step(clock: &mut ReverseClock, ms: f32, rate: f32) -> (f32, bool) {
        clock.advance(Duration::from_secs_f32(ms / 1000.0), rate, FPS, END)
    }

    fn assert_within_one_frame(actual: f32, expected: f32, what: &str) {
        assert!(
            (actual - expected).abs() <= 1.0 / 30.0 + 1e-4,
            "{what}: got {actual:.6}s, expected {expected:.3}s (±1 frame)"
        );
    }

    #[test]
    fn reverse_clock_matches_wall_time_at_2ms_and_8ms() {
        for (step_ms, count) in [(2.0_f32, 500), (8.0, 125)] {
            let mut clock = ReverseClock::new(20.0);
            let mut changes = 0;
            for _ in 0..count {
                let (_, changed) = step(&mut clock, step_ms, 1.0);
                if changed {
                    changes += 1;
                }
            }
            assert_within_one_frame(clock.position(), 19.0, "1x reverse over 1s");
            assert!(
                changes >= 29,
                "every 30fps frame boundary must be published"
            );
        }
    }

    #[test]
    fn reverse_clock_handles_jitter_and_2x() {
        let mut jitter = ReverseClock::new(20.0);
        for _ in 0..100 {
            for ms in [1.0_f32, 2.0, 3.0, 4.0] {
                step(&mut jitter, ms, 1.0);
            }
        }
        assert_within_one_frame(jitter.position(), 19.0, "jittered 1x reverse");

        let mut fast = ReverseClock::new(20.0);
        for _ in 0..500 {
            step(&mut fast, 2.0, 2.0);
        }
        assert_within_one_frame(fast.position(), 18.0, "2x reverse over 1s");
    }

    #[test]
    fn reverse_clock_handles_midway_rate_change_and_rebase() {
        let mut clock = ReverseClock::new(20.0);
        for _ in 0..250 {
            step(&mut clock, 2.0, 1.0);
        }
        for _ in 0..250 {
            step(&mut clock, 2.0, 2.0);
        }
        assert_within_one_frame(clock.position(), 18.5, "1x then 2x reverse");

        // Relocation while reversing (a seek under the held J) restarts from
        // the new playhead; switching direction/pausing starts a fresh clock.
        clock.rebase(15.0);
        for _ in 0..125 {
            step(&mut clock, 2.0, 1.0);
        }
        assert_within_one_frame(clock.position(), 14.75, "reverse after seek");
        let mut forward_restart = ReverseClock::new(clock.position());
        for _ in 0..50 {
            step(&mut forward_restart, 5.0, 1.0);
        }
        assert_within_one_frame(forward_restart.position(), 14.5, "reverse restarted");

        // A blocked window gap is capped at 100 ms rather than jumping.
        step(&mut forward_restart, 1000.0, 1.0);
        assert_within_one_frame(forward_restart.position(), 14.4, "capped long gap");
    }

    #[test]
    fn reverse_clock_stops_at_zero_and_never_goes_negative() {
        let mut clock = ReverseClock::new(0.05);
        let (position, changed) = step(&mut clock, 100.0, 1.0);
        assert_eq!(position, 0.0);
        assert!(changed, "reaching zero always publishes the stopping frame");
        let (again, changed_again) = step(&mut clock, 50.0, 1.0);
        assert_eq!(again, 0.0);
        assert!(changed_again, "zero stays an edge frame");
    }

    /// TEST-07: every start/rate/gap combination over ten seconds of reverse
    /// must stay within one 30 fps frame of wall time. Printed rows let the
    /// same matrix document a pre-fix failure and its post-fix pass.
    #[test]
    fn long_timeline_reverse_10s_matrix_stays_within_one_frame() {
        let scenarios: [(&str, Vec<f32>); 3] = [
            ("2ms", vec![2.0; 5000]),
            ("8ms", vec![8.0; 1250]),
            ("mixed", [1.0_f32, 2.0, 3.0, 4.0].repeat(1000)),
        ];
        let mut failures = Vec::new();
        for start in [20.0_f32, 600.0, 1800.0, 3600.0, 7200.0] {
            for rate in [1.0_f32, 2.0] {
                for (gap_name, gaps) in &scenarios {
                    let mut clock = ReverseClock::new(start);
                    let end = 9000.0_f32;
                    let mut published = 0usize;
                    for ms in gaps {
                        let (_, changed) =
                            clock.advance(Duration::from_secs_f32(ms / 1000.0), rate, FPS, end);
                        if changed {
                            published += 1;
                        }
                    }
                    let expected = (start - rate * gaps.iter().sum::<f32>() / 1000.0).max(0.0);
                    let actual = clock.position();
                    let drift_frames = (actual - expected) * FPS as f32;
                    println!(
                        "TEST07_MATRIX start={start:.0} rate={rate:.0} gap={gap_name} actual={actual:.6} expected={expected:.3} drift_frames={drift_frames:.3} published={published}"
                    );
                    if (actual - expected).abs() > 1.0 / FPS as f32 + 1e-4 {
                        failures.push(format!(
                            "start={start:.0} rate={rate:.0} gap={gap_name}: actual={actual:.6} expected={expected:.3} drift={drift_frames:.3} frames"
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "TEST-07 long reverse drift exceeded one frame:\n{}",
            failures.join("\n")
        );
    }

    /// TEST-07: drive the same `reverse_tick` entry the production timer
    /// calls, with a controlled playhead standing in for `Studio.playhead`.
    /// For every start/rate/gap over ten seconds, check the internal clock,
    /// the f32 display position, the frame the monitor would be asked for,
    /// frame-change dedup, and that display rounding never causes a rebase.
    #[test]
    fn reverse_production_path_10s_matrix_tracks_internal_and_published_frames() {
        let scenarios: [(&str, Vec<f32>); 3] = [
            ("2ms", vec![2.0; 5000]),
            ("8ms", vec![8.0; 1250]),
            ("mixed", [1.0_f32, 2.0, 3.0, 4.0].repeat(1000)),
        ];
        let mut failures = Vec::new();
        for start in [20.0_f32, 600.0, 1800.0, 3600.0, 7200.0] {
            for rate in [1.0_f32, 2.0] {
                for (gap_name, gaps) in &scenarios {
                    let end = 9000.0_f32;
                    let mut clock = ReverseClock::new(start);
                    let mut playhead = start;
                    let mut published: Vec<i64> = Vec::new();
                    let mut tick_count = 0usize;
                    let mut zeroed = false;
                    let mut dropped_secs = 0.0_f64;
                    let mut case_failures: Vec<String> = Vec::new();
                    for ms in gaps {
                        let dt = Duration::from_secs_f32(ms / 1000.0);
                        let tick = reverse_tick(&mut clock, &mut playhead, dt, rate, FPS, end);
                        tick_count += 1;
                        dropped_secs = (dropped_secs + dt.as_secs_f64() * f64::from(rate))
                            .min(f64::from(start));
                        if tick.position != playhead {
                            case_failures.push(format!(
                                "tick {} position {:.6} != playhead {:.6}",
                                tick_count, tick.position, playhead
                            ));
                        }
                        if clock.display != playhead {
                            case_failures.push(format!(
                                "tick {} display {:.6} is not the playhead {:.6}",
                                tick_count, clock.display, playhead
                            ));
                        }
                        let shown = (f64::from(playhead) * FPS + 1e-6).floor() as i64;
                        if tick.changed {
                            if tick.frame != shown {
                                case_failures.push(format!(
                                    "tick {} published frame {} but playhead frame is {}",
                                    tick_count, tick.frame, shown
                                ));
                            }
                            let interior = playhead > 0.0 && playhead < end;
                            if interior {
                                if let Some(previous) = published.last() {
                                    if *previous <= tick.frame {
                                        case_failures.push(format!(
                                            "tick {} repeated/non-decreasing frame {} after {}",
                                            tick_count, tick.frame, previous
                                        ));
                                    }
                                }
                            }
                            published.push(tick.frame);
                        } else if published.last().copied() != Some(shown) {
                            case_failures.push(format!(
                                "tick {} skipped publishing frame {} when its predecessor was {:?}",
                                tick_count,
                                shown,
                                published.last()
                            ));
                        }
                        if tick.at_zero {
                            zeroed = true;
                            break; // production pauses on this callback
                        }
                    }
                    let raw_expected = f64::from(start) - dropped_secs;
                    let expected = if raw_expected <= 1e-9 {
                        0.0
                    } else {
                        raw_expected
                    };
                    let actual = clock.position_secs();
                    let drift_frames = (actual - expected) * FPS;
                    let display_drift_frames = (f64::from(playhead) - expected) * FPS;
                    if (actual - expected).abs() > 1e-6 {
                        case_failures.push(format!("internal {actual:.6} vs expected {expected:.6} ({drift_frames:+.3} frames)"));
                    }
                    if display_drift_frames.abs() > 1.0 {
                        case_failures.push(format!(
                            "display {:.6} drifted {display_drift_frames:+.3} frames",
                            playhead
                        ));
                    }
                    let expected_publications = f64::from(rate) * 10.0 * FPS;
                    if (published.len() as f64 - expected_publications).abs() > 5.0 {
                        case_failures.push(format!(
                            "published {} frames, expected about {:.0}",
                            published.len(),
                            expected_publications
                        ));
                    }
                    if start == 20.0 && rate == 2.0 {
                        if !zeroed || !published.last().is_some_and(|f| *f == 0) {
                            case_failures
                                .push("expected to reach zero and publish frame 0".to_string());
                        }
                    }
                    println!(
                        "TEST07_PROD start={start:.0} rate={rate:.0} gap={gap_name} internal={actual:.6} expected={expected:.6} drift_frames={drift_frames:+.4} playhead={playhead:.6} display_drift_frames={display_drift_frames:+.4} published={} first_frame={:?} last_frame={:?} zeroed={zeroed}",
                        published.len(),
                        published.first(),
                        published.last()
                    );
                    if !case_failures.is_empty() {
                        failures.push(format!(
                            "start={start:.0} rate={rate:.0} gap={gap_name}: {}",
                            case_failures.join("; ")
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "TEST-07 production reverse path failures:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn reverse_production_path_rate_change_relocation_pause_direction_zero_and_cap() {
        let end = 9000.0_f32;

        // Mid-walk rate change at an hour-plus position.
        let mut clock = ReverseClock::new(7200.0);
        let mut playhead = 7200.0_f32;
        for _ in 0..500 {
            let tick = reverse_tick(
                &mut clock,
                &mut playhead,
                Duration::from_secs_f32(0.002),
                1.0,
                FPS,
                end,
            );
            assert_eq!(tick.position, playhead);
        }
        assert!(
            (clock.position_secs() - 7199.0).abs() < 1e-6,
            "1x 7200s 1s: {}",
            clock.position_secs()
        );
        for _ in 0..500 {
            let tick = reverse_tick(
                &mut clock,
                &mut playhead,
                Duration::from_secs_f32(0.002),
                2.0,
                FPS,
                end,
            );
            assert_eq!(tick.position, playhead);
        }
        assert!(
            (clock.position_secs() - 7197.0).abs() < 1e-6,
            "2x after 1x: {}",
            clock.position_secs()
        );
        assert!((f64::from(playhead) - 7197.0).abs() <= f64::from(1.0 / 30.0));

        // Relocation under held J: write a new studio playhead without rebasing.
        playhead = 1800.0;
        let relocated = reverse_tick(
            &mut clock,
            &mut playhead,
            Duration::from_secs_f32(0.002),
            1.0,
            FPS,
            end,
        );
        assert!(
            relocated.changed,
            "first tick after a seek publishes its frame"
        );
        assert!(
            (clock.position_secs() - 1799.998).abs() < 1e-6,
            "seek restart: {}",
            clock.position_secs()
        );
        assert_eq!(clock.display, playhead);
        assert_eq!(
            relocated.frame,
            (f64::from(playhead) * FPS + 1e-6).floor() as i64
        );
        for _ in 0..99 {
            reverse_tick(
                &mut clock,
                &mut playhead,
                Duration::from_secs_f32(0.002),
                1.0,
                FPS,
                end,
            );
        }
        assert!(
            (clock.position_secs() - 1799.8).abs() < 1e-6,
            "after seek + 100 ticks: {}",
            clock.position_secs()
        );

        // K pauses; the next J builds a fresh clock from the paused playhead.
        let paused = playhead;
        let mut resumed_clock = ReverseClock::new(paused);
        let mut resumed_playhead = paused;
        for _ in 0..100 {
            reverse_tick(
                &mut resumed_clock,
                &mut resumed_playhead,
                Duration::from_secs_f32(0.002),
                1.0,
                FPS,
                end,
            );
        }
        assert!((resumed_clock.position_secs() - (f64::from(paused) - 0.2)).abs() < 1e-6);

        // Direction change: forward playback moves the playhead; a later J
        // starts a fresh clock at the new position (forward's audio clock is
        // untouched in the non-reverse branch).
        let moved_forward = 3601.5_f32;
        let mut switched_clock = ReverseClock::new(moved_forward);
        let mut switched_playhead = moved_forward;
        for _ in 0..250 {
            reverse_tick(
                &mut switched_clock,
                &mut switched_playhead,
                Duration::from_secs_f32(0.002),
                2.0,
                FPS,
                end,
            );
        }
        assert!(
            (switched_clock.position_secs() - 3600.5).abs() < 1e-6,
            "reverse after forward: {}",
            switched_clock.position_secs()
        );

        // Reaching zero at 2x from 20 s with 8 ms gaps: 1250 ticks = 10 s.
        let mut zero_clock = ReverseClock::new(20.0);
        let mut zero_playhead = 20.0_f32;
        let mut zero_tick = None;
        let mut zero_frames = Vec::new();
        for i in 0..1250 {
            let tick = reverse_tick(
                &mut zero_clock,
                &mut zero_playhead,
                Duration::from_secs_f32(0.008),
                2.0,
                FPS,
                end,
            );
            if tick.changed {
                zero_frames.push(tick.frame);
            }
            zero_tick = Some(tick);
            if tick.at_zero {
                assert_eq!(
                    i, 1249,
                    "2x 20 s must hit zero on the last tick, not earlier"
                );
                break;
            }
        }
        let stopped = zero_tick.expect("a tick ran");
        assert!(
            stopped.at_zero && stopped.changed,
            "zero is an edge frame that publishes"
        );
        assert_eq!(stopped.position, 0.0);
        assert_eq!(zero_playhead, 0.0);
        assert_eq!(stopped.frame, 0);
        assert_eq!(zero_clock.position_secs(), 0.0);
        assert_eq!(zero_frames.last().copied(), Some(0));
        let again = reverse_tick(
            &mut zero_clock,
            &mut zero_playhead,
            Duration::from_secs_f32(0.05),
            2.0,
            FPS,
            end,
        );
        assert_eq!(again.position, 0.0);
        assert!(again.at_zero && again.changed);
        assert_eq!(again.frame, 0);

        // Existing 100 ms gap cap still holds at 7200 s.
        let mut capped_clock = ReverseClock::new(7200.0);
        let mut capped_playhead = 7200.0_f32;
        let capped = reverse_tick(
            &mut capped_clock,
            &mut capped_playhead,
            Duration::from_millis(250),
            1.0,
            FPS,
            end,
        );
        assert!(
            (capped_clock.position_secs() - 7199.9).abs() < 1e-6,
            "250 ms gap capped to 100 ms: {}",
            capped_clock.position_secs()
        );
        assert_eq!(capped.position, capped_playhead);
        let capped_again = reverse_tick(
            &mut capped_clock,
            &mut capped_playhead,
            Duration::from_millis(1000),
            1.0,
            FPS,
            end,
        );
        assert!(
            (capped_clock.position_secs() - 7199.8).abs() < 1e-6,
            "1000 ms gap capped to 100 ms: {}",
            capped_clock.position_secs()
        );
        assert_eq!(capped_again.position, capped_playhead);
    }
}

#[cfg(test)]
mod trim_compare_tests {
    use super::*;
    use concat_doc::commands::Command;
    use concat_doc::model::{LaneId, Media, MediaId, MediaKind, Size};
    use concat_doc::{Rate, Tick, TickDur};
    use concat_host::AppDirs;
    use concat_host::projects;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    struct Card {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    }

    impl Card {
        fn from_image(image: &slint::Image) -> Self {
            let buffer = image.to_rgba8().expect("trim card converts to RGBA");
            Self {
                width: buffer.width(),
                height: buffer.height(),
                rgba: buffer.as_bytes().to_vec(),
            }
        }

        fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
            let at = ((y * self.width + x) * 4) as usize;
            [
                self.rgba[at],
                self.rgba[at + 1],
                self.rgba[at + 2],
                self.rgba[at + 3],
            ]
        }

        fn luma(&self, x: i32, y: i32) -> f64 {
            let p = self.pixel(x as u32, y as u32);
            (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0
        }

        /// Reads the 16-bit frame barcode along the bottom of HD.mp4.
        fn barcode(&self) -> Result<u32, String> {
            if self.width != 320 {
                return Err(format!("unexpected card width {}", self.width));
            }
            let y = (f64::from(self.height) * (842.0 / 1080.0)).round() as i32;
            let mut bits = Vec::with_capacity(16);
            for i in 0..16 {
                let cx = (f64::from(self.width) * (i as f64 + 0.5) / 16.0).round() as i32;
                let mut levels = Vec::with_capacity(9);
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        levels.push(self.luma(cx + dx, y + dy));
                    }
                }
                let high = levels.iter().copied().fold(f64::MIN, f64::max);
                let low = levels.iter().copied().fold(f64::MAX, f64::min);
                if low > 175.0 {
                    bits.push(1u8);
                } else if high < 80.0 {
                    bits.push(0u8);
                } else {
                    return Err(format!(
                        "low contrast at bit {i} (x={cx}, y={y}, low={low:.1}, high={high:.1})"
                    ));
                }
            }
            if bits[..2] != [1, 0] || bits[13..] != [1, 1, 0] {
                return Err(format!(
                    "no unambiguous barcode at these coordinates: {bits:?}"
                ));
            }
            let mut value = 0u32;
            for (bit, set) in bits[2..13].iter().enumerate() {
                if *set != 0 {
                    value |= 1 << bit;
                }
            }
            Ok(value)
        }
    }

    struct Fixture {
        studio: Studio,
        root: PathBuf,
        rate: Rate,
        lane: LaneId,
        media: MediaId,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn hd_path() -> Option<PathBuf> {
        std::env::var_os("CONCAT_TEST05_HD").map(PathBuf::from)
    }

    fn fixture_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "concat-test05-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).expect("fixture root");
        root
    }

    fn add_range(
        studio: &mut Studio,
        media: MediaId,
        lane: LaneId,
        start: Tick,
        from: TickDur,
        to: TickDur,
    ) {
        studio
            .apply(Command::AddClipRange {
                media,
                lane: Some(lane),
                start,
                source_from: from,
                source_to: Some(to),
                sound_only: false,
                ripple: false,
            })
            .expect("clip range is placed");
    }

    fn open_hd_fixture(rate: Rate, canvas: [u8; 4]) -> Fixture {
        let hd = hd_path().expect("CONCAT_TEST05_HD is set for this test");
        assert!(hd.is_file(), "HD source exists at {}", hd.display());
        let root = fixture_root();
        let dirs = AppDirs::under(&root.join("app"));
        let host = Host::start_for_test(dirs).expect("isolated host");
        let mut studio = Studio::new(host);
        let info = projects::create(
            root.to_str().expect("fixture path"),
            "project",
            1920,
            1080,
            i64::from(rate.num()),
            i64::from(rate.den()),
            canvas,
        )
        .expect("project");
        studio.open_project(info).expect("project opens");
        let media = Media {
            path: hd.to_string_lossy().into_owned(),
            name: "HD.mp4".to_owned(),
            size: Size::new(1920, 1080),
            kind: MediaKind::Video,
            length: Some(doc_view::len(60.0)),
            has_sound: true,
            ..Media::default()
        };
        let media = studio
            .apply(Command::AddMedia { media })
            .expect("media is added")
            .typed::<MediaId>()
            .expect("media id");
        let lane = doc_view::lanes(studio.committed())[0];
        Fixture {
            studio,
            root,
            rate,
            lane,
            media,
        }
    }

    fn place_source_frames(
        fixture: &mut Fixture,
        start_frame: i64,
        source_from: TickDur,
        frames: i64,
    ) {
        let start = fixture.rate.frame_start(start_frame).expect("start tick");
        let len = TickDur::new(fixture.rate.frame_start(frames).expect("frame span").get());
        let to = TickDur::new(source_from.get() + len.get());
        add_range(
            &mut fixture.studio,
            fixture.media,
            fixture.lane,
            start,
            source_from,
            to,
        );
    }

    fn park_playhead(fixture: &mut Fixture, frame: i64) {
        let at = fixture.rate.frame_start(frame).expect("playhead tick");
        fixture.studio.playhead = doc_view::secs(at) as f32;
        fixture.studio.refresh_trim_compare();
    }

    /// A 1920x1080 project at `rate` with A using source [0, cut) and B
    /// starting on the same source at 20 s, both on the main lane, and the
    /// playhead parked on the cut.
    fn cut_fixture(rate: Rate, cut_frames: i64, canvas: [u8; 4]) -> Fixture {
        let mut fixture = open_hd_fixture(rate, canvas);
        place_source_frames(&mut fixture, 0, TickDur::ZERO, cut_frames);
        let source_20s = TickDur::from_whole_seconds(20).expect("20 s");
        place_source_frames(&mut fixture, cut_frames, source_20s, cut_frames);
        fixture.studio.flush_commit();
        park_playhead(&mut fixture, cut_frames);
        fixture
    }

    fn card_pair(fixture: &mut Fixture) -> (Card, Card) {
        assert!(
            fixture.studio.trim_compare_on,
            "trim compare is on at the cut"
        );
        (
            Card::from_image(&fixture.studio.trim_compare_left),
            Card::from_image(&fixture.studio.trim_compare_right),
        )
    }

    fn assert_canvas(card: &Card, canvas: [u8; 4]) {
        let pixel = card.pixel(card.width / 2, card.height / 2);
        assert_eq!(
            &pixel[..3],
            &canvas[..3],
            "a gap frame is painted with the project canvas"
        );
    }

    /// TEST-06 regression: hovering 20 s and then dragging the ruler to 15 s
    /// must not leave the monitor stuck on the hovered 20 s frame (F600).
    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn scrub_and_seek_clear_a_stale_hover_preview() {
        let mut fixture = open_hd_fixture(Rate::FPS_30, [0, 0, 0, 255]);
        place_source_frames(&mut fixture, 0, TickDur::ZERO, 1800);
        fixture.studio.flush_commit();
        fixture.studio.prefs.preview_axis = true;
        fixture.studio.prefs.preview_axis_audio = false;

        fixture.studio.hover(20.0);
        assert_eq!(fixture.studio.monitor_time(), 20.0);
        fixture.studio.scrub_picking(15.0);
        assert_eq!(fixture.studio.playhead, 15.0);
        assert_eq!(
            fixture.studio.monitor_time(),
            15.0,
            "scrubbing from 20 s to 15 s must show 15 s, not the stale hover"
        );

        fixture.studio.hover(20.0);
        fixture.studio.seek(7.0);
        assert_eq!(
            fixture.studio.monitor_time(),
            7.0,
            "a seek must also leave hover preview behind"
        );
    }

    #[test]
    fn computed_pair_tracks_the_frame_grid_and_rejects_project_edges() {
        for (rate, cut_frames) in [
            (Rate::FPS_30, 300_i64),
            (Rate::FPS_25, 250_i64),
            (Rate::FPS_29_97, 300_i64),
        ] {
            let duration = rate.frame_start(1800).expect("duration");
            let cut = rate.frame_start(cut_frames).expect("cut");
            let pair = trim_compare_frames(rate, cut, duration).expect("interior pair");
            assert_eq!((pair.left, pair.right), (cut_frames - 1, cut_frames));
            assert_eq!(
                pair.left_time,
                doc_view::secs(rate.frame_start(cut_frames - 1).unwrap())
            );
            assert_eq!(
                pair.right_time,
                doc_view::secs(rate.frame_start(cut_frames).unwrap())
            );
            assert!(
                trim_compare_frames(rate, Tick::ZERO, duration).is_none(),
                "the project head has no left frame"
            );
            assert!(
                trim_compare_frames(rate, duration, duration).is_none(),
                "the project tail has no right frame"
            );
            let one = rate.frame_start(1).unwrap();
            assert!(trim_compare_frames(rate, Tick::ZERO, one).is_none());
            assert!(trim_compare_frames(rate, one, one).is_none());
            let two = rate.frame_start(2).unwrap();
            let only_cut = trim_compare_frames(rate, one, two).expect("only interior cut");
            assert_eq!((only_cut.left, only_cut.right), (0, 1));
            assert!(trim_compare_frames(rate, two, two).is_none());
        }
        let rate = Rate::FPS_30;
        let duration = rate.frame_start(400).unwrap();
        let frame_300 = rate.frame_start(300).unwrap();
        let frame_ticks = rate.frame_start(301).unwrap().get() - frame_300.get();
        let just_before = Tick::new(frame_300.get() + frame_ticks / 2 - 1);
        let snapped = trim_compare_frames(rate, just_before, duration).unwrap();
        assert_eq!((snapped.left, snapped.right), (299, 300));
        let just_after = Tick::new(frame_300.get() + frame_ticks / 2 + 1);
        let snapped = trim_compare_frames(rate, just_after, duration).unwrap();
        assert_eq!((snapped.left, snapped.right), (300, 301));
    }

    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn hd_30fps_cut_shows_last_source_frame_before_and_first_after() {
        let mut fixture = cut_fixture(Rate::FPS_30, 300, [0, 0, 0, 255]);
        let pair = trim_compare_frames(
            Rate::FPS_30,
            Rate::FPS_30.frame_start(300).unwrap(),
            Rate::FPS_30.frame_start(1800).unwrap(),
        )
        .expect("interior cut");
        assert_eq!(
            (pair.left, pair.right),
            (299, 300),
            "project/timeline frames"
        );
        let (left, right) = card_pair(&mut fixture);
        assert_eq!(
            (left.barcode(), right.barcode()),
            (Ok(299), Ok(600)),
            "HD source-frame barcodes: 30 fps project frame 299 maps to source 299, B starts at source 600"
        );
    }

    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn hd_25fps_cut_shows_last_timeline_frame_before_and_first_after() {
        let mut fixture = cut_fixture(Rate::FPS_25, 250, [0, 0, 0, 255]);
        let pair = trim_compare_frames(
            Rate::FPS_25,
            Rate::FPS_25.frame_start(250).unwrap(),
            Rate::FPS_25.frame_start(1800).unwrap(),
        )
        .expect("interior cut");
        assert_eq!(
            (pair.left, pair.right),
            (249, 250),
            "project/timeline frames"
        );
        let (left, right) = card_pair(&mut fixture);
        assert_eq!(
            (left.barcode(), right.barcode()),
            (Ok(298), Ok(600)),
            "HD source-frame barcodes: 25 fps project frame 249 (9.96 s) maps to 30 fps source frame 298; B source starts at 600"
        );
    }

    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn hd_2997fps_cut_shows_last_frame_before_and_first_after() {
        let mut fixture = cut_fixture(Rate::FPS_29_97, 300, [0, 0, 0, 255]);
        let pair = trim_compare_frames(
            Rate::FPS_29_97,
            Rate::FPS_29_97.frame_start(300).unwrap(),
            Rate::FPS_29_97.frame_start(1800).unwrap(),
        )
        .expect("interior cut");
        assert_eq!(
            (pair.left, pair.right),
            (299, 300),
            "project/timeline frames"
        );
        let (left, right) = card_pair(&mut fixture);
        // The engine quantises a clip's source in-point onto the project
        // frame grid (resolve.rs::build_timeline); at 30000/1001, source
        // 20.000 s is project frame 599 (19.9866 s), so the first frame of
        // B really shows source frame 599. The compare pair matches that
        // grid; barcode values are 30 fps HD source-frame labels, not the
        // 29.97 project frame numbers.
        assert_eq!(
            (left.barcode(), right.barcode()),
            (Ok(299), Ok(599)),
            "HD source-frame barcodes: 29.97 fps project frame 299 maps to source 299 and B's grid-aligned source is 599"
        );
    }

    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn hd_gap_edges_use_canvas_and_neighbour_frames() {
        let canvas = [12, 34, 56, 255];
        let mut fixture = open_hd_fixture(Rate::FPS_30, canvas);
        place_source_frames(&mut fixture, 0, TickDur::ZERO, 10);
        let source_20s = TickDur::from_whole_seconds(20).expect("20 s");
        place_source_frames(&mut fixture, 15, source_20s, 10);
        fixture.studio.flush_commit();
        park_playhead(&mut fixture, 10);
        let (left, right) = card_pair(&mut fixture);
        assert_eq!(left.barcode(), Ok(9), "last frame before the gap");
        assert_canvas(&right, canvas);
        park_playhead(&mut fixture, 15);
        let (left, right) = card_pair(&mut fixture);
        assert_canvas(&left, canvas);
        assert_eq!(right.barcode(), Ok(600), "first frame after the gap");
    }

    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn hd_single_frame_clip_has_valid_sides_including_canvas() {
        let canvas = [12, 34, 56, 255];
        let mut fixture = open_hd_fixture(Rate::FPS_30, canvas);
        place_source_frames(&mut fixture, 5, TickDur::ZERO, 1);
        let source_20s = TickDur::from_whole_seconds(20).expect("20 s");
        place_source_frames(&mut fixture, 6, source_20s, 10);
        fixture.studio.flush_commit();
        park_playhead(&mut fixture, 5);
        let (left, right) = card_pair(&mut fixture);
        assert_canvas(&left, canvas);
        assert_eq!(right.barcode(), Ok(0), "the single frame is source frame 0");
        park_playhead(&mut fixture, 6);
        let (left, right) = card_pair(&mut fixture);
        assert_eq!(left.barcode(), Ok(0), "the single frame before the cut");
        assert_eq!(right.barcode(), Ok(600), "the next clip's first frame");
    }

    #[test]
    #[ignore = "requires CONCAT_TEST05_HD set to the task's practice/HD.mp4"]
    fn hd_project_head_and_tail_do_not_show_two_views() {
        let mut fixture = open_hd_fixture(Rate::FPS_30, [0, 0, 0, 255]);
        place_source_frames(&mut fixture, 0, TickDur::ZERO, 10);
        fixture.studio.flush_commit();
        park_playhead(&mut fixture, 0);
        assert!(
            !fixture.studio.trim_compare_on,
            "a cut at the project head has no left frame"
        );
        park_playhead(&mut fixture, 10);
        assert!(
            !fixture.studio.trim_compare_on,
            "a cut at the project tail has no right frame"
        );
    }
}
