use crate::{
    android::ffi::{self, SurfaceEncoderEvent},
    hwcodec::{HwRamEncoder, HwRamEncoderConfig},
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{bail, bytes::Bytes, ResultType};
use std::time::Duration;

/// An Android encoder the system composes the screen into directly, so pixels never reach the CPU.
pub struct SurfaceEncoder {
    config: HwRamEncoderConfig,
    h264: bool,
    bitrate: u32,
}

impl SurfaceEncoder {
    pub fn start(config: HwRamEncoderConfig, fps: u32) -> ResultType<Self> {
        let Some(codec_name) = config.mc_name.clone() else {
            bail!("no MediaCodec name for {}", config.name);
        };
        let h264 = config.name.contains("h264");
        let bitrate = Self::calc_bitrate(&config, config.quality);
        if !ffi::start_surface_encoder(&codec_name, h264, bitrate, fps)? {
            bail!("{codec_name} refused to start");
        }
        Ok(Self {
            config,
            h264,
            bitrate,
        })
    }

    /// `None` means the screen did not change within `timeout`.
    pub fn next_frame(&mut self, timeout: Duration) -> ResultType<Option<VideoFrame>> {
        let frame = match ffi::take_surface_encoder_event(timeout) {
            Some(SurfaceEncoderEvent::Frame(frame)) => frame,
            Some(SurfaceEncoderEvent::Failed) => bail!("surface encoder failed"),
            None => return Ok(None),
        };
        let frames = EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                data: Bytes::from(frame.data),
                key: frame.key,
                pts: frame.pts_us / 1000,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        let mut vf = VideoFrame::new();
        if self.h264 {
            vf.set_h264s(frames);
        } else {
            vf.set_h265s(frames);
        }
        Ok(Some(vf))
    }

    /// `limit` is in kbit/s.
    pub fn set_quality(&mut self, ratio: f32, limit: Option<u32>) {
        let bitrate = Self::calc_bitrate(&self.config, ratio).min(limit.unwrap_or(u32::MAX));
        let bitrate = HwRamEncoder::check_bitrate_range(&self.config, bitrate);
        if bitrate != self.bitrate {
            self.bitrate = bitrate;
            ffi::call_main_service_set_by_name(
                "surface_encoder_bitrate",
                Some(&bitrate.to_string()),
                None,
            )
            .ok();
        }
    }

    pub fn request_key_frame(&self) {
        ffi::call_main_service_set_by_name("surface_encoder_key_frame", None, None).ok();
    }

    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn calc_bitrate(config: &HwRamEncoderConfig, ratio: f32) -> u32 {
        let bitrate = HwRamEncoder::bitrate(&config.name, config.width, config.height, ratio);
        HwRamEncoder::check_bitrate_range(config, bitrate)
    }
}

impl Drop for SurfaceEncoder {
    fn drop(&mut self) {
        ffi::stop_surface_encoder();
    }
}
