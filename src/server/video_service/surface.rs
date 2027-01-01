//! Android screen streaming with an encoder that takes the screen as a surface.
//!
//! The generic loop in the parent module copies every frame through the CPU and paces itself with
//! sleeps. Here the encoder wakes this thread, so a frame leaves as soon as it is encoded.

use super::*;
use scrap::surface_encoder::SurfaceEncoder;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

// The phone uses less if its screen or its encoder is slower.
const MAX_FPS: u32 = 120;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

// Set when this device cannot do it; the generic loop takes over until the app restarts.
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
static LAST_SEQ: AtomicU32 = AtomicU32::new(0);

pub(super) fn usable(vs: &VideoService) -> bool {
    vs.source.is_monitor()
        && !UNAVAILABLE.load(Ordering::Relaxed)
        // A screenshot needs pixels, which only the generic loop has.
        && !screenshot_pending(vs.idx)
        && HwRamEncoder::try_get(Encoder::negotiated_codec()).is_some()
}

fn screenshot_pending(display_idx: usize) -> bool {
    SCREENSHOTS
        .lock()
        .unwrap()
        .contains_key(&(VideoSource::Monitor, display_idx))
}

fn give_up(reason: impl std::fmt::Display) -> hbb_common::anyhow::Error {
    log::error!("surface encoder unavailable, use the generic encoder: {reason}");
    UNAVAILABLE.store(true, Ordering::Relaxed);
    anyhow!("SWITCH")
}

pub(super) fn run(vs: VideoService) -> ResultType<()> {
    let display_idx = vs.idx;
    let sp = vs.sp;
    let c = get_capturer(VideoSource::Monitor, display_idx, false)?;
    if let Err(e) = check_change_scale(true) {
        try_broadcast_display_changed(&sp, display_idx, &c, true).ok();
        bail!(e);
    }

    let codec_format = Encoder::negotiated_codec();
    let Some(hw) = HwRamEncoder::try_get(codec_format) else {
        bail!("SWITCH");
    };
    let (mut quality, client_record) = {
        let mut video_qos = VIDEO_QOS.lock().unwrap();
        ((video_qos.ratio(), None), video_qos.record())
    };
    let record_incoming = config::option2bool(
        "allow-auto-record-incoming",
        &Config::get_option("allow-auto-record-incoming"),
    );
    let recorder = get_recorder(record_incoming, display_idx, false);
    let mut encoder = SurfaceEncoder::start(
        HwRamEncoderConfig {
            name: hw.name,
            mc_name: hw.mc_name,
            width: c.width,
            height: c.height,
            quality: quality.0,
            keyframe_interval: None,
        },
        MAX_FPS,
    )
    .map_err(give_up)?;
    {
        let mut video_qos = VIDEO_QOS.lock().unwrap();
        video_qos.store_bitrate(encoder.bitrate());
        video_qos.set_support_changing_quality(&sp.name(), true);
    }
    log::info!("surface encoder: {codec_format:?}, {}x{}", c.width, c.height);
    sp.set_option_bool(OPTION_REFRESH, false);

    let mut frame_controller = VideoFrameController::new(display_idx);
    let started = Instant::now();
    let mut got_frame = false;
    let mut last_check_displays = Instant::now();
    let (mut second_instant, mut send_counter) = (Instant::now(), 0);

    while sp.ok() {
        {
            let mut video_qos = VIDEO_QOS.lock().unwrap();
            let wanted = (video_qos.ratio(), scrap::android::surface_bitrate_limit());
            if quality != wanted {
                quality = wanted;
                encoder.set_quality(quality.0, quality.1);
                video_qos.store_bitrate(encoder.bitrate());
            }
            if client_record != video_qos.record() {
                bail!("SWITCH");
            }
            if second_instant.elapsed() > Duration::from_secs(1) {
                second_instant = Instant::now();
                video_qos.update_display_data(&sp.name(), send_counter);
                send_counter = 0;
            }
        }
        if codec_format != Encoder::negotiated_codec() {
            bail!("SWITCH");
        }
        check_privacy_mode_changed(&sp, display_idx, &c)?;
        sp.snapshot(|sps| {
            // Restart so that the new viewer begins with a key frame.
            if sps.has_subscribes() {
                bail!("SWITCH");
            }
            Ok(())
        })?;
        if sp.is_option_true(OPTION_REFRESH) {
            sp.set_option_bool(OPTION_REFRESH, false);
            try_broadcast_display_changed(&sp, display_idx, &c, true)?;
            encoder.request_key_frame();
        } else if last_check_displays.elapsed() > Duration::from_secs(1) {
            last_check_displays = Instant::now();
            try_broadcast_display_changed(&sp, display_idx, &c, false)?;
        }
        if let Some(screenshot) = SCREENSHOTS
            .lock()
            .unwrap()
            .get_mut(&(VideoSource::Monitor, display_idx))
        {
            // The generic loop takes it and then switches back here.
            screenshot.restore_vram = true;
            bail!("SWITCH");
        }

        let mut vf = match encoder.next_frame(POLL_INTERVAL).map_err(give_up)? {
            Some(vf) => vf,
            None if !got_frame && started.elapsed() > FIRST_FRAME_TIMEOUT => {
                return Err(give_up("no frame after start"));
            }
            None => continue,
        };
        got_frame = true;
        vf.display = display_idx as _;
        let seq = LAST_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        vf.seq = seq;
        let size = vf.compute_size() as _;
        let mut msg = Message::new();
        msg.set_video_frame(vf);
        if let Some(r) = recorder.lock().unwrap().as_mut() {
            r.write_message(&msg, c.width, c.height);
        }
        frame_controller.reset();
        let viewers = sp.send_video_frame(msg);
        scrap::android::surface_frame_sent(&viewers, seq, size);
        frame_controller.set_send(Instant::now(), viewers);
        send_counter += 1;
        wait_fetched(&mut frame_controller, &sp, &c)?;
    }
    Ok(())
}

// Returns once every viewer took the frame, so a slow network backs up into the encoder queue,
// which drops frames, instead of into an unbounded channel.
fn wait_fetched(
    frame_controller: &mut VideoFrameController,
    sp: &GenericService,
    c: &CapturerInfo,
) -> ResultType<()> {
    let display_idx = frame_controller.display_idx;
    let mut fetched = HashSet::new();
    let begin = Instant::now();
    while fetched.len() < frame_controller.send_conn_ids.len() && begin.elapsed() < FETCH_TIMEOUT {
        check_privacy_mode_changed(sp, display_idx, c)?;
        frame_controller.try_wait_next(&mut fetched, 300);
    }
    DISPLAY_CONN_IDS.lock().unwrap().remove(&display_idx);
    Ok(())
}
