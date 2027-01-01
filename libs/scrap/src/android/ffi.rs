use jni::objects::JByteBuffer;
use jni::objects::JString;
use jni::objects::JValue;
use jni::sys::{jboolean, jint, jlong};
use jni::JNIEnv;
use jni::{
    objects::{GlobalRef, JClass, JObject},
    strings::JNIString,
    JavaVM,
};

use crate::{
    encoded_queue::{EncodedFrame, EncodedQueue},
    flow_gate::FlowGate,
};
use base::message_proto::MultiClipboards;
use hbb_common::protobuf::Message;
use jni::errors::{Error as JniError, Result as JniResult};
use lazy_static::lazy_static;
use serde::Deserialize;
use std::collections::HashSet;
use std::convert::TryFrom;
use std::ops::Not;
use std::os::raw::c_void;
use std::sync::{Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

lazy_static! {
    static ref JVM: RwLock<Option<JavaVM>> = RwLock::new(None);
    static ref MAIN_SERVICE_CTX: RwLock<Option<GlobalRef>> = RwLock::new(None); // MainService -> video service / audio service / info
    static ref APPLICATION_CONTEXT: RwLock<Option<GlobalRef>> = RwLock::new(None);
    static ref VIDEO_RAW: Mutex<FrameRaw> = Mutex::new(FrameRaw::new("video", MAX_VIDEO_FRAME_TIMEOUT));
    static ref SURFACE_ENCODER: (Mutex<SurfaceEncoderState>, Condvar) = Default::default();
    static ref AUDIO_RAW: Mutex<FrameRaw> = Mutex::new(FrameRaw::new("audio", MAX_AUDIO_FRAME_TIMEOUT));
    static ref NDK_CONTEXT_INITED: Mutex<bool> = Default::default();
    static ref MEDIA_CODEC_INFOS: RwLock<Option<MediaCodecInfos>> = RwLock::new(None);
    static ref CLIPBOARD_MANAGER: RwLock<Option<GlobalRef>> = RwLock::new(None);
    static ref CLIPBOARDS_HOST: Mutex<Option<MultiClipboards>> = Mutex::new(None);
    static ref CLIPBOARDS_CLIENT: Mutex<Option<MultiClipboards>> = Mutex::new(None);
}

// android.media.MediaCodec.BUFFER_FLAG_*
const BUFFER_FLAG_KEY_FRAME: jint = 1;
const BUFFER_FLAG_CODEC_CONFIG: jint = 2;

// What Java_ffi_FFI_onSurfaceEncoderFrame asks the encoder to do. Same as in SurfaceEncoder.kt.
const ENCODER_MAKE_KEY_FRAME: jint = 1;
const ENCODER_PAUSE: jint = 2;

#[derive(Default)]
struct SurfaceEncoderState {
    // Callbacks of an encoder that was already replaced carry an older session and are ignored.
    session: jint,
    queue: EncodedQueue,
    gate: FlowGate,
    paused: bool,
    failed: bool,
}

impl SurfaceEncoderState {
    fn restart(&mut self) {
        *self = Self {
            session: self.session.wrapping_add(1),
            // It belongs to the connections, not to the encoder.
            gate: std::mem::take(&mut self.gate),
            ..Default::default()
        };
    }

    /// Returns true if a paused encoder has to go on.
    fn should_resume(&mut self) -> bool {
        if !self.paused || self.queue.len() > 0 || !self.gate.has_room(0, Instant::now()) {
            return false;
        }
        self.paused = false;
        true
    }
}

pub enum SurfaceEncoderEvent {
    Frame(EncodedFrame),
    Failed,
}

const MAX_VIDEO_FRAME_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_AUDIO_FRAME_TIMEOUT: Duration = Duration::from_millis(1000);

struct FrameRaw {
    name: &'static str,
    data: Vec<u8>,
    ready: bool,
    last_update: Instant,
    timeout: Duration,
    enable: bool,
}

impl FrameRaw {
    fn new(name: &'static str, timeout: Duration) -> Self {
        FrameRaw {
            name,
            data: Vec::new(),
            ready: false,
            last_update: Instant::now(),
            timeout,
            enable: false,
        }
    }

    fn set_enable(&mut self, value: bool) {
        self.enable = value;
        self.ready = false;
        self.data = Vec::new();
    }

    fn update(&mut self, data: *mut u8, len: usize) {
        if self.enable.not() || data.is_null() || len == 0 {
            return;
        }
        let src = unsafe { std::slice::from_raw_parts(data, len) };
        self.data.clear();
        self.data.extend_from_slice(src);
        self.ready = true;
        self.last_update = Instant::now();
    }

    fn take<'a>(&mut self, dst: &mut Vec<u8>, last: &mut Vec<u8>) -> Option<()> {
        if self.enable.not() || !self.ready {
            return None;
        }
        if self.last_update.elapsed() > self.timeout {
            log::trace!("Failed to take {} raw,timeout!", self.name);
            return None;
        }
        self.ready = false;
        // Never true: `last` starts empty and only `would_block_if_equal` fills it. Left off on
        // purpose: Android sends a frame only when the screen recomposes, so repeats are rare.
        if last.len() == self.data.len() && crate::would_block_if_equal(last, &self.data).is_err()
        {
            return None;
        }
        std::mem::swap(dst, &mut self.data);
        Some(())
    }
}

pub fn get_video_raw<'a>(dst: &mut Vec<u8>, last: &mut Vec<u8>) -> Option<()> {
    VIDEO_RAW.lock().ok()?.take(dst, last)
}

pub fn get_audio_raw<'a>(dst: &mut Vec<u8>, last: &mut Vec<u8>) -> Option<()> {
    AUDIO_RAW.lock().ok()?.take(dst, last)
}

pub fn get_clipboards(client: bool) -> Option<MultiClipboards> {
    if client {
        CLIPBOARDS_CLIENT.lock().ok()?.take()
    } else {
        CLIPBOARDS_HOST.lock().ok()?.take()
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onVideoFrameUpdate(
    env: JNIEnv,
    _class: JClass,
    buffer: JObject,
) {
    let jb = JByteBuffer::from(buffer);
    if let Ok(data) = env.get_direct_buffer_address(&jb) {
        if let Ok(len) = env.get_direct_buffer_capacity(&jb) {
            VIDEO_RAW.lock().unwrap().update(data, len);
        }
    }
}

/// Returns ENCODER_* flags.
#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onSurfaceEncoderFrame(
    env: JNIEnv,
    _class: JClass,
    session: jint,
    buffer: JObject,
    offset: jint,
    size: jint,
    flags: jint,
    pts_us: jlong,
) -> jint {
    let jb = JByteBuffer::from(buffer);
    let (Ok(data), Ok(capacity)) = (
        env.get_direct_buffer_address(&jb),
        env.get_direct_buffer_capacity(&jb),
    ) else {
        return 0;
    };
    let (Ok(offset), Ok(size)) = (usize::try_from(offset), usize::try_from(size)) else {
        return 0;
    };
    if data.is_null() || offset.saturating_add(size) > capacity {
        return 0;
    }
    let data = unsafe { std::slice::from_raw_parts(data.add(offset), size) };
    let (state, ready) = &*SURFACE_ENCODER;
    let mut state = state.lock().unwrap();
    if state.session != session {
        return 0;
    }
    if flags & BUFFER_FLAG_CODEC_CONFIG != 0 {
        state.queue.set_config(data);
        return 0;
    }
    let key = flags & BUFFER_FLAG_KEY_FRAME != 0;
    let now = Instant::now();
    let mut actions = 0;
    if state.queue.push(data, key, pts_us, now) {
        actions |= ENCODER_MAKE_KEY_FRAME;
    }
    let room = state.queue.len() < 2 && state.gate.has_room(state.queue.bytes(), now);
    if !state.paused && !room {
        state.paused = true;
        actions |= ENCODER_PAUSE;
    }
    ready.notify_one();
    actions
}

/// Asks for a paused encoder whether it may go on for one picture.
#[no_mangle]
pub extern "system" fn Java_ffi_FFI_maySurfaceEncoderGoOn(
    _env: JNIEnv,
    _class: JClass,
    session: jint,
) -> jboolean {
    let mut state = SURFACE_ENCODER.0.lock().unwrap();
    let waiting = state.queue.bytes();
    let may = state.session == session && state.gate.has_some_room(waiting, Instant::now());
    if may {
        state.paused = false;
    }
    may as _
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onSurfaceEncoderError(
    _env: JNIEnv,
    _class: JClass,
    session: jint,
) {
    let (state, ready) = &*SURFACE_ENCODER;
    let mut state = state.lock().unwrap();
    if state.session == session {
        state.failed = true;
        ready.notify_one();
    }
}

pub fn take_surface_encoder_event(timeout: Duration) -> Option<SurfaceEncoderEvent> {
    let (state, ready) = &*SURFACE_ENCODER;
    let deadline = Instant::now() + timeout;
    let mut state = state.lock().unwrap();
    loop {
        if state.failed {
            return Some(SurfaceEncoderEvent::Failed);
        }
        if let Some(frame) = state.queue.pop() {
            return Some(SurfaceEncoderEvent::Frame(frame));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        state = ready.wait_timeout(state, left).unwrap().0;
    }
}

pub fn surface_frame_sent(viewers: &HashSet<i32>, seq: u32, size: usize) {
    update_gate(|gate| gate.sent(viewers.iter().copied(), seq, size, Instant::now()));
}

pub fn surface_frame_arrived(viewer: i32, seq: u32) {
    update_gate(|gate| gate.arrived(viewer, seq, Instant::now()));
}

pub fn surface_viewer_left(viewer: i32) {
    update_gate(|gate| gate.left(viewer));
}

/// kbit/s, or None while the network is fast enough for everything.
pub fn surface_bitrate_limit() -> Option<u32> {
    SURFACE_ENCODER.0.lock().unwrap().gate.bitrate()
}

fn update_gate(update: impl FnOnce(&mut FlowGate)) {
    let resume = {
        let mut state = SURFACE_ENCODER.0.lock().unwrap();
        update(&mut state.gate);
        state.should_resume()
    };
    if resume {
        call_main_service_set_by_name("surface_encoder_resume", None, None).ok();
    }
}

pub fn start_surface_encoder(
    codec_name: &str,
    h264: bool,
    kbps: u32,
    fps: u32,
) -> JniResult<bool> {
    let session = {
        let mut state = SURFACE_ENCODER.0.lock().unwrap();
        state.restart();
        state.session
    };
    if let (Some(jvm), Some(ctx)) = (
        JVM.read().unwrap().as_ref(),
        MAIN_SERVICE_CTX.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        env.with_local_frame(10, |env| -> JniResult<bool> {
            let codec_name = env.new_string(codec_name)?;
            env.call_method(
                ctx,
                "rustStartSurfaceEncoder",
                "(ILjava/lang/String;ZII)Z",
                &[
                    JValue::Int(session),
                    JValue::Object(&JObject::from(codec_name)),
                    JValue::Bool(h264 as _),
                    JValue::Int(kbps as _),
                    JValue::Int(fps as _),
                ],
            )?
            .z()
        })
    } else {
        Err(JniError::ThrowFailed(-1))
    }
}

pub fn stop_surface_encoder() {
    SURFACE_ENCODER.0.lock().unwrap().restart();
    call_main_service_set_by_name("surface_encoder_stop", None, None).ok();
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onAudioFrameUpdate(
    env: JNIEnv,
    _class: JClass,
    buffer: JObject,
) {
    let jb = JByteBuffer::from(buffer);
    if let Ok(data) = env.get_direct_buffer_address(&jb) {
        if let Ok(len) = env.get_direct_buffer_capacity(&jb) {
            AUDIO_RAW.lock().unwrap().update(data, len);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onClipboardUpdate(
    env: JNIEnv,
    _class: JClass,
    buffer: JByteBuffer,
) {
    if let Ok(data) = env.get_direct_buffer_address(&buffer) {
        if let Ok(len) = env.get_direct_buffer_capacity(&buffer) {
            let data = unsafe { std::slice::from_raw_parts(data, len) };
            if let Ok(clips) = MultiClipboards::parse_from_bytes(&data[1..]) {
                let is_client = data[0] == 1;
                if is_client {
                    *CLIPBOARDS_CLIENT.lock().unwrap() = Some(clips);
                } else {
                    *CLIPBOARDS_HOST.lock().unwrap() = Some(clips);
                }
            }
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_setFrameRawEnable(
    env: JNIEnv,
    _class: JClass,
    name: JString,
    value: jboolean,
) {
    let mut env = env;
    if let Ok(name) = env.get_string(&name) {
        let name: String = name.into();
        let value = value.eq(&1);
        if name.eq("video") {
            VIDEO_RAW.lock().unwrap().set_enable(value);
        } else if name.eq("audio") {
            AUDIO_RAW.lock().unwrap().set_enable(value);
        }
    };
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_init(env: JNIEnv, _class: JClass, ctx: JObject) {
    log::debug!("MainService init from java");
    if let Ok(jvm) = env.get_java_vm() {
        let java_vm = jvm.get_java_vm_pointer() as *mut c_void;
        let mut jvm_lock = JVM.write().unwrap();
        if jvm_lock.is_none() {
            *jvm_lock = Some(jvm);
        }
        drop(jvm_lock);
        if let Ok(context) = env.new_global_ref(ctx) {
            let context_jobject = context.as_obj().as_raw() as *mut c_void;
            *MAIN_SERVICE_CTX.write().unwrap() = Some(context);
            init_ndk_context(java_vm, context_jobject);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_setClipboardManager(
    env: JNIEnv,
    _class: JClass,
    clipboard_manager: JObject,
) {
    log::debug!("ClipboardManager init from java");
    if let Ok(jvm) = env.get_java_vm() {
        let java_vm = jvm.get_java_vm_pointer() as *mut c_void;
        let mut jvm_lock = JVM.write().unwrap();
        if jvm_lock.is_none() {
            *jvm_lock = Some(jvm);
        }
        drop(jvm_lock);
        if let Ok(manager) = env.new_global_ref(clipboard_manager) {
            *CLIPBOARD_MANAGER.write().unwrap() = Some(manager);
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct MediaCodecInfo {
    pub name: String,
    pub is_encoder: bool,
    #[serde(default)]
    pub hw: Option<bool>, // api 29+
    pub mime_type: String,
    pub surface: bool,
    pub nv12: bool,
    #[serde(default)]
    pub low_latency: Option<bool>, // api 30+, decoder
    pub min_bitrate: u32,
    pub max_bitrate: u32,
    pub min_width: usize,
    pub max_width: usize,
    pub min_height: usize,
    pub max_height: usize,
}

#[derive(Debug, Deserialize, Clone)]
pub struct MediaCodecInfos {
    pub version: usize,
    pub w: usize, // aligned
    pub h: usize, // aligned
    pub codecs: Vec<MediaCodecInfo>,
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_setCodecInfo(env: JNIEnv, _class: JClass, info: JString) {
    let mut env = env;
    if let Ok(info) = env.get_string(&info) {
        let info: String = info.into();
        if let Ok(infos) = serde_json::from_str::<MediaCodecInfos>(&info) {
            *MEDIA_CODEC_INFOS.write().unwrap() = Some(infos);
        }
    }
}

pub fn get_codec_info() -> Option<MediaCodecInfos> {
    MEDIA_CODEC_INFOS.read().unwrap().as_ref().cloned()
}

pub fn clear_codec_info() {
    *MEDIA_CODEC_INFOS.write().unwrap() = None;
}

// another way to fix "reference table overflow" error caused by new_string and call_main_service_pointer_input frequently called
// is below, but here I change kind from string to int for performance
/*
        env.with_local_frame(10, || {
            let kind = env.new_string(kind)?;
            env.call_method(
                ctx,
                "rustPointerInput",
                "(Ljava/lang/String;III)V",
                &[
                    JValue::Object(&JObject::from(kind)),
                    JValue::Int(mask),
                    JValue::Int(x),
                    JValue::Int(y),
                ],
            )?;
            Ok(JObject::null())
        })?;
*/
pub fn call_main_service_pointer_input(kind: &str, mask: i32, x: i32, y: i32) -> JniResult<()> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.read().unwrap().as_ref(),
        MAIN_SERVICE_CTX.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        let kind = if kind == "touch" { 0 } else { 1 };
        env.call_method(
            ctx,
            "rustPointerInput",
            "(IIII)V",
            &[
                JValue::Int(kind),
                JValue::Int(mask),
                JValue::Int(x),
                JValue::Int(y),
            ],
        )?;
        return Ok(());
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_main_service_key_event(data: &[u8]) -> JniResult<()> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.read().unwrap().as_ref(),
        MAIN_SERVICE_CTX.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        // The thread stays attached between key events, so free the array with a frame.
        env.with_local_frame(2, |env| -> JniResult<()> {
            let data = env.byte_array_from_slice(data)?;

            env.call_method(
                ctx,
                "rustKeyEventInput",
                "([B)V",
                &[JValue::Object(&JObject::from(data))],
            )?;
            Ok(())
        })?;
        return Ok(());
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

fn _call_clipboard_manager<S, T>(name: S, sig: T, args: &[JValue]) -> JniResult<()>
where
    S: Into<JNIString>,
    T: Into<JNIString> + AsRef<str>,
{
    if let (Some(jvm), Some(cm)) = (
        JVM.read().unwrap().as_ref(),
        CLIPBOARD_MANAGER.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread()?;
        env.call_method(cm, name, sig, args)?;
        return Ok(());
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_clipboard_manager_update_clipboard(data: &[u8]) -> JniResult<()> {
    if let (Some(jvm), Some(cm)) = (
        JVM.read().unwrap().as_ref(),
        CLIPBOARD_MANAGER.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread()?;
        // A thread that was already attached stays attached, so free the array with a frame.
        let result = env.with_local_frame(2, |env| -> JniResult<()> {
            let data = env.byte_array_from_slice(data)?;

            env.call_method(
                cm,
                "rustUpdateClipboard",
                "([B)V",
                &[JValue::Object(&JObject::from(data))],
            )?;
            Ok(())
        });
        // A pending exception would fail every later JNI call on this thread.
        if env.exception_check()? {
            env.exception_clear()?;
        }
        return result;
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_clipboard_manager_enable_client_clipboard(enable: bool) -> JniResult<()> {
    _call_clipboard_manager(
        "rustEnableClientClipboard",
        "(Z)V",
        &[JValue::Bool(jboolean::from(enable))],
    )
}

pub fn call_main_service_get_by_name(name: &str) -> JniResult<String> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.read().unwrap().as_ref(),
        MAIN_SERVICE_CTX.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        let res = env.with_local_frame(10, |env| -> JniResult<String> {
            let name = env.new_string(name)?;
            let res = env
                .call_method(
                    ctx,
                    "rustGetByName",
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&JObject::from(name))],
                )?
                .l()?;
            let res = JString::from(res);
            let res = env.get_string(&res)?;
            let res = res.to_string_lossy().to_string();
            Ok(res)
        })?;
        Ok(res)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_main_service_set_by_name(
    name: &str,
    arg1: Option<&str>,
    arg2: Option<&str>,
) -> JniResult<()> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.read().unwrap().as_ref(),
        MAIN_SERVICE_CTX.read().unwrap().as_ref(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        env.with_local_frame(10, |env| -> JniResult<()> {
            let name = env.new_string(name)?;
            let arg1 = env.new_string(arg1.unwrap_or(""))?;
            let arg2 = env.new_string(arg2.unwrap_or(""))?;

            env.call_method(
                ctx,
                "rustSetByName",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Object(&JObject::from(name)),
                    JValue::Object(&JObject::from(arg1)),
                    JValue::Object(&JObject::from(arg2)),
                ],
            )?;
            Ok(())
        })?;
        return Ok(());
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

// Difference between MainService, MainActivity, JNI_OnLoad:
//  jvm is the same, ctx is different and ctx of JNI_OnLoad is null.
//  cpal: all three works
//  Service(GetByName, ...): only ctx from MainService works, so use 2 init context functions
// On app start: JNI_OnLoad or MainActivity init context
// On service start first time: MainService replace the context

fn init_ndk_context(java_vm: *mut c_void, context_jobject: *mut c_void) {
    let mut lock = NDK_CONTEXT_INITED.lock().unwrap();
    if *lock {
        unsafe {
            ndk_context::release_android_context();
        }
        *lock = false;
    }
    unsafe {
        ndk_context::initialize_android_context(java_vm, context_jobject);
        #[cfg(feature = "hwcodec")]
        hwcodec::android::ffmpeg_set_java_vm(java_vm);
    }
    *lock = true;
}

fn try_init_rustls_platform_verifier(env: &mut JNIEnv, context_jobject: *mut c_void) {
    use hbb_common::config::ANDROID_RUSTLS_PLATFORM_VERIFIER_INITIALIZED as INITIALIZED;
    use std::sync::atomic::Ordering;
    let initialized = INITIALIZED.load(Ordering::Relaxed);
    if !initialized {
        let ctx_for_rustls = unsafe { JObject::from_raw(context_jobject as jni::sys::jobject) };
        if let Err(e) =
            hbb_common::rustls_platform_verifier::android::init_hosted(env, ctx_for_rustls)
        {
            log::error!("Failed to initialize rustls-platform-verifier: {:?}", e);
        } else {
            INITIALIZED.store(true, Ordering::Relaxed);
            log::info!("rustls-platform-verifier initialized successfully");
        }
    }
}

// https://cjycode.com/flutter_rust_bridge/guides/how-to/ndk-init
#[no_mangle]
pub extern "C" fn JNI_OnLoad(vm: jni::JavaVM, res: *mut std::os::raw::c_void) -> jni::sys::jint {
    if let Ok(env) = vm.get_env() {
        let vm = vm.get_java_vm_pointer() as *mut std::os::raw::c_void;
        init_ndk_context(vm, res);
    }
    jni::JNIVersion::V6.into()
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onAppStart(mut env: JNIEnv, _class: JClass, ctx: JObject) {
    if ctx.is_null() {
        log::error!("application context is null");
        return;
    }
    if APPLICATION_CONTEXT.read().unwrap().is_some() {
        log::info!("application context already initialized");
        return;
    }
    if let Ok(jvm) = env.get_java_vm() {
        if let Ok(context) = env.new_global_ref(ctx) {
            let java_vm = jvm.get_java_vm_pointer() as *mut c_void;
            let context_jobject = context.as_obj().as_raw() as *mut c_void;
            *APPLICATION_CONTEXT.write().unwrap() = Some(context);
            *JVM.write().unwrap() = Some(jvm);
            if let Err(error) = base::fs::android::initialize(call_document_storage) {
                log::error!("Unable to initialize document storage: {}", error);
            }
            try_init_rustls_platform_verifier(&mut env, context_jobject);
        }
    }
}

fn call_document_storage(request: &str) -> hbb_common::ResultType<String> {
    use hbb_common::anyhow::anyhow;

    const LOCAL_REFS: i32 = 4;
    let context = APPLICATION_CONTEXT
        .read()
        .unwrap()
        .clone()
        .ok_or(anyhow!("Android application context is unavailable"))?;
    let jvm = JVM.read().unwrap();
    let jvm = jvm.as_ref().ok_or(anyhow!("Android VM is unavailable"))?;
    let mut env = jvm.attach_current_thread_as_daemon()?;
    let result = env.with_local_frame(LOCAL_REFS, |env| -> JniResult<String> {
        let request = env.new_string(request)?;
        let value = env
            .call_method(
                &context,
                "rustDocumentStorage",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&JObject::from(request))],
            )?
            .l()?;
        let value = JString::from(value);
        let value = env.get_string(&value)?;
        Ok(value.into())
    });
    if result.is_err() && env.exception_check()? {
        env.exception_clear()?;
    }
    Ok(result?)
}
