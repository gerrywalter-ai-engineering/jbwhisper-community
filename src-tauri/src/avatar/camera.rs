//! The live avatar as a system camera: "JBWhisper Avatar" in Teams, Zoom,
//! Meet, the Camera app - anything that opens cameras through Windows.
//!
//! Two native pieces (see native/avatar-camera, based on smourier/VCamSample,
//! MIT):
//! - a media source DLL, registered once machine-wide; Windows' camera Frame
//!   Server loads it whenever an app opens the camera, and it draws the
//!   latest frame from a shared memory block at its own steady 30 fps;
//! - this module: it registers the virtual camera with Windows
//!   (`MFCreateVirtualCamera`, for as long as JBWhisper runs) and writes
//!   every frame the avatar window shows into that shared memory.
//!
//! Built so that nothing can stall: the avatar window hands frames over and
//! never waits; a single "latest frame" slot replaces anything not yet
//! written (no queue that could grow); the writer thread decodes and copies
//! with a lock-free seqlock the camera reads without waiting either. A camera
//! nobody has opened yet is simply not written to.
// Media Foundation, COM and shared memory are only reachable through FFI.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use serde::Serialize;

use crate::error::{AppError, Result};

/// The camera's media source, as registered by its DLL.
pub const CAMERA_CLSID: &str = "{E6B67303-874B-4BED-80A6-CC55DB00DE34}";
/// What apps list (Windows appends " (Windows Virtual Camera)").
pub const CAMERA_NAME: &str = "JBWhisper Avatar";
/// Where the DLL is installed for the Frame Server (LocalService can read it).
pub const INSTALL_DIR: &str = r"C:\ProgramData\JBWhisper\AvatarCamera";
pub const DLL_NAME: &str = "JBWhisperAvatarCamera.dll";

// Shared memory layout: native/avatar-camera/src/SharedFrame.h.
const NAME_GLOBAL: &str = r"Global\JBWhisperAvatarCamera";
const NAME_LOCAL: &str = r"Local\JBWhisperAvatarCamera";
const MAGIC: u32 = 0x4357_424A;
const MAX_SIDE: u32 = 1024;
const HEADER_BYTES: usize = 64;
const TOTAL_BYTES: usize = HEADER_BYTES + (MAX_SIDE as usize) * (MAX_SIDE as usize) * 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraStatus {
    /// The media source DLL is registered with Windows.
    pub registered: bool,
    /// JBWhisper has the virtual camera registered right now.
    pub running: bool,
    /// An app has the camera open (its shared memory exists).
    pub in_use: bool,
    /// Frames written since start.
    pub frames: u64,
    pub error: Option<String>,
}

struct Runtime {
    /// The newest frame (JPEG) not yet written; replaced, never queued.
    latest: Mutex<Option<Vec<u8>>>,
    wake: Condvar,
    running: AtomicBool,
    in_use: AtomicBool,
    frames: AtomicU64,
    error: Mutex<Option<String>>,
    /// Stops the camera thread.
    stop: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

fn runtime() -> &'static Arc<Runtime> {
    static RUNTIME: OnceLock<Arc<Runtime>> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let runtime = Arc::new(Runtime {
            latest: Mutex::new(None),
            wake: Condvar::new(),
            running: AtomicBool::new(false),
            in_use: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            error: Mutex::new(None),
            stop: Mutex::new(None),
        });
        let writer = Arc::clone(&runtime);
        let _ = std::thread::Builder::new()
            .name("avatar-camera-frames".into())
            .spawn(move || platform::write_frames(&writer));
        runtime
    })
}

fn set_error(message: Option<String>) {
    *runtime()
        .error
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = message;
}

pub fn status() -> CameraStatus {
    let runtime = runtime();
    CameraStatus {
        registered: platform::is_registered(),
        running: runtime.running.load(Ordering::SeqCst),
        in_use: runtime.in_use.load(Ordering::SeqCst),
        frames: runtime.frames.load(Ordering::Relaxed),
        error: runtime
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
    }
}

/// Hand over the frame the avatar window shows. Returns at once.
pub fn submit(jpeg: Vec<u8>) {
    let runtime = runtime();
    if !runtime.running.load(Ordering::Relaxed) {
        return;
    }
    *runtime
        .latest
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(jpeg);
    runtime.wake.notify_one();
}

/// Register the virtual camera with Windows (installing the media source
/// once, with an administrator prompt, if it is not registered yet).
pub fn start(bundled_dll: Option<std::path::PathBuf>) -> Result<CameraStatus> {
    let runtime = runtime();
    if runtime.running.load(Ordering::SeqCst) {
        return Ok(status());
    }
    let bundled = bundled_dll.filter(|path| path.exists());
    // Installed once; installed again only when this build carries a changed
    // media source (otherwise camera fixes would never reach Windows).
    let outdated = bundled
        .as_deref()
        .is_some_and(|dll| !platform::is_current(dll));
    if !platform::is_registered() || outdated {
        let dll = bundled
            .ok_or_else(|| AppError::validation("The avatar camera is not part of this build"))?;
        platform::install(&dll)?;
        if !platform::is_registered() {
            return Err(AppError::validation(
                "The avatar camera was not registered (the administrator prompt was declined?)",
            ));
        }
    }
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    std::thread::Builder::new()
        .name("avatar-camera".into())
        .spawn(move || platform::hold_camera(&ready_tx, &stop_rx))
        .map_err(|error| {
            AppError::internal(format!("could not start the camera thread: {error}"))
        })?;
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| AppError::internal("Windows did not register the camera in time"))??;
    *runtime.stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop_tx);
    runtime.running.store(true, Ordering::SeqCst);
    set_error(None);
    tracing::info!(target: "live", "avatar camera registered with Windows");
    Ok(status())
}

/// At JBWhisper's launch: bring the camera up without any prompt, only when
/// it is already installed and current. Otherwise it waits for the avatar,
/// whose start may ask for the one administrator approval.
pub fn start_if_installed(bundled_dll: Option<std::path::PathBuf>) -> Result<Option<CameraStatus>> {
    let current = bundled_dll.as_deref().is_none_or(platform::is_current);
    if !platform::is_registered() || !current {
        return Ok(None);
    }
    start(bundled_dll).map(Some)
}

/// Remove the virtual camera (apps lose the device).
pub fn stop() -> CameraStatus {
    let runtime = runtime();
    if let Some(stop) = runtime
        .stop
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        let _ = stop.send(());
    }
    runtime.running.store(false, Ordering::SeqCst);
    status()
}

#[cfg(windows)]
mod platform {
    use std::os::windows::process::CommandExt;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::PoisonError;
    use std::time::{Duration, Instant};

    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::MediaFoundation::{
        IMFAsyncCallback, MFCreateVirtualCamera, MFShutdown, MFStartup,
        MFVirtualCameraAccess_CurrentUser, MFVirtualCameraLifetime_Session,
        MFVirtualCameraType_SoftwareCameraSource, MFSTARTUP_FULL, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::Memory::{
        MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
        MEMORY_MAPPED_VIEW_ADDRESS,
    };
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    use super::{
        Runtime, CAMERA_CLSID, CAMERA_NAME, DLL_NAME, HEADER_BYTES, INSTALL_DIR, MAGIC, MAX_SIDE,
        NAME_GLOBAL, NAME_LOCAL, TOTAL_BYTES,
    };
    use crate::error::{AppError, Result};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn is_registered() -> bool {
        let key = format!(r"HKLM\Software\Classes\CLSID\{CAMERA_CLSID}\InprocServer32");
        std::process::Command::new("reg")
            .args(["query", &key, "/ve"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|out| {
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DLL_NAME)
            })
            .unwrap_or(false)
    }

    /// Whether the installed media source is byte-identical to this build's.
    pub fn is_current(bundled: &std::path::Path) -> bool {
        let installed = std::path::Path::new(INSTALL_DIR).join(DLL_NAME);
        match (std::fs::read(bundled), std::fs::read(installed)) {
            (Ok(ours), Ok(theirs)) => ours == theirs,
            _ => false,
        }
    }

    /// Copy the media source where the Frame Server may read it and register
    /// it - one administrator prompt, only on first use or after an update.
    /// A loaded old copy is renamed aside (Windows allows that) and the Frame
    /// Server restarted so it loads the new one.
    pub fn install(bundled: &std::path::Path) -> Result<()> {
        let target = format!(r"{INSTALL_DIR}\{DLL_NAME}");
        let script = format!(
            "New-Item -ItemType Directory -Force '{INSTALL_DIR}' | Out-Null; \
             Get-ChildItem '{INSTALL_DIR}' -Filter '*.old' | Remove-Item -Force -ErrorAction SilentlyContinue; \
             if (Test-Path '{target}') {{ Move-Item -LiteralPath '{target}' -Destination ('{target}.' + [DateTime]::Now.Ticks + '.old') -Force }}; \
             Copy-Item -LiteralPath '{}' -Destination '{target}' -Force; \
             $p = Start-Process regsvr32 -ArgumentList '/s','\"{target}\"' -Wait -PassThru; \
             Restart-Service FrameServer -Force -ErrorAction SilentlyContinue; exit $p.ExitCode",
            bundled.display().to_string().replace('\'', "''")
        );
        let verb = HSTRING::from("runas");
        let file = HSTRING::from("powershell.exe");
        let parameters = HSTRING::from(format!(
            "-NoProfile -WindowStyle Hidden -Command \"{script}\""
        ));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: `info` and the strings it points to live across the call.
        unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
            AppError::validation(format!(
                "The camera setup needs administrator approval: {error}"
            ))
        })?;
        if info.hProcess.is_invalid() {
            return Err(AppError::internal("the camera setup did not start"));
        }
        // SAFETY: a process handle we own; closed below.
        unsafe {
            WaitForSingleObject(info.hProcess, 60_000);
            let mut code = 1u32;
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
            if code != 0 {
                return Err(AppError::internal(format!(
                    "registering the camera failed (exit {code})"
                )));
            }
        }
        Ok(())
    }

    /// Holds the virtual camera for as long as JBWhisper wants it: Windows
    /// keeps a session camera while its object lives (COM, this thread).
    pub fn hold_camera(ready: &Sender<Result<()>>, stop: &Receiver<()>) {
        // SAFETY: COM and Media Foundation for this thread only; undone below.
        let started = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)
        };
        if let Err(error) = started {
            let _ = ready.send(Err(AppError::internal(format!(
                "Media Foundation did not start: {error}"
            ))));
            return;
        }
        let name = HSTRING::from(CAMERA_NAME);
        let source = HSTRING::from(CAMERA_CLSID);
        // SAFETY: valid strings for the duration of the call.
        let camera = unsafe {
            MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                PCWSTR(name.as_ptr()),
                PCWSTR(source.as_ptr()),
                None,
            )
        };
        let camera = match camera {
            Ok(camera) => camera,
            Err(error) => {
                let _ = ready.send(Err(AppError::internal(format!(
                    "Windows refused the virtual camera: {error}"
                ))));
                unsafe {
                    let _ = MFShutdown();
                    CoUninitialize();
                }
                return;
            }
        };
        // SAFETY: the camera object is used on this thread only.
        if let Err(error) = unsafe { camera.Start(None::<&IMFAsyncCallback>) } {
            let _ = ready.send(Err(AppError::internal(format!(
                "the virtual camera did not start: {error}"
            ))));
            unsafe {
                let _ = camera.Remove();
                let _ = MFShutdown();
                CoUninitialize();
            }
            return;
        }
        let _ = ready.send(Ok(()));
        let _ = stop.recv(); // until JBWhisper stops it (or exits)
                             // SAFETY: as above. Remove, not Shutdown (VCamSample: Shutdown twice
                             // keeps the source from being removed).
        unsafe {
            let _ = camera.Remove();
            drop(camera);
            let _ = MFShutdown();
            CoUninitialize();
        }
        tracing::info!(target: "live", "avatar camera removed");
    }

    /// The shared memory the camera created, while an app has it open.
    struct Mapping {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
    }

    impl Mapping {
        fn open() -> Option<Self> {
            for name in [NAME_GLOBAL, NAME_LOCAL] {
                let name = HSTRING::from(name);
                // SAFETY: a valid name; the handle is owned by the Mapping.
                if let Ok(handle) =
                    unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) }
                {
                    let view =
                        unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, TOTAL_BYTES) };
                    if view.Value.is_null() {
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        continue;
                    }
                    return Some(Self { handle, view });
                }
            }
            None
        }

        fn base(&self) -> *mut u8 {
            self.view.Value.cast()
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: the view and handle this Mapping opened.
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// The writer: newest frame in, decoded once, copied with the seqlock.
    pub fn write_frames(runtime: &Runtime) {
        let mut mapping: Option<Mapping> = None;
        let mut next_try = Instant::now();
        loop {
            let jpeg = {
                let mut slot = runtime
                    .latest
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                while slot.is_none() {
                    let (next, _) = runtime
                        .wake
                        .wait_timeout(slot, Duration::from_millis(1000))
                        .unwrap_or_else(PoisonError::into_inner);
                    slot = next;
                }
                slot.take()
            };
            let Some(jpeg) = jpeg else { continue };
            if !runtime.running.load(Ordering::Relaxed) {
                mapping = None;
                continue;
            }
            if mapping.is_none() && Instant::now() >= next_try {
                mapping = Mapping::open();
                next_try = Instant::now() + Duration::from_secs(1);
            }
            runtime.in_use.store(mapping.is_some(), Ordering::Relaxed);
            let Some(map) = &mapping else { continue };
            let Ok(image) = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            else {
                continue;
            };
            let rgba = image.to_rgba8();
            let (width, height) = (rgba.width(), rgba.height());
            if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
                continue;
            }
            write_frame(map.base(), width, height, rgba.as_raw());
            runtime.frames.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Seqlock write (SharedFrame.h): odd while writing, even when complete.
    fn write_frame(base: *mut u8, width: u32, height: u32, rgba: &[u8]) {
        use std::sync::atomic::{fence, AtomicI64, AtomicU32, AtomicU64};
        // SAFETY: `base` maps TOTAL_BYTES; offsets are within the header and
        // the pixel area is checked against MAX_SIDE above. The sequence is a
        // naturally aligned i64 at offset 24 of a page-aligned view.
        unsafe {
            let magic = &*base.cast::<AtomicU32>();
            if magic.load(Ordering::Acquire) != MAGIC {
                return; // not initialised by the camera yet
            }
            let sequence = &*base.add(24).cast::<AtomicI64>();
            let start = sequence.load(Ordering::Relaxed);
            let writing = if start & 1 == 0 { start + 1 } else { start + 2 };
            sequence.store(writing, Ordering::Relaxed);
            fence(Ordering::Release);
            base.add(8).cast::<u32>().write_volatile(width);
            base.add(12).cast::<u32>().write_volatile(height);
            base.add(16).cast::<u32>().write_volatile(width * 4);
            let pixels = std::slice::from_raw_parts_mut(
                base.add(HEADER_BYTES),
                (width * height * 4) as usize,
            );
            // RGBA -> BGRA
            for (out, input) in pixels.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                out[0] = input[2];
                out[1] = input[1];
                out[2] = input[0];
                out[3] = 255;
            }
            let written = &*base.add(32).cast::<AtomicU64>();
            written.store(
                windows::Win32::System::SystemInformation::GetTickCount64(),
                Ordering::Relaxed,
            );
            fence(Ordering::Release);
            sequence.store(writing + 1, Ordering::Release);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::Runtime;
    use crate::error::{AppError, Result};

    pub fn is_registered() -> bool {
        false
    }
    pub fn is_current(_: &std::path::Path) -> bool {
        true
    }
    pub fn install(_: &std::path::Path) -> Result<()> {
        Err(AppError::validation("The avatar camera needs Windows 11"))
    }
    pub fn hold_camera(
        ready: &std::sync::mpsc::Sender<Result<()>>,
        _: &std::sync::mpsc::Receiver<()>,
    ) {
        let _ = ready.send(Err(AppError::validation(
            "The avatar camera needs Windows 11",
        )));
    }
    pub fn write_frames(_: &Runtime) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_dropped_while_the_camera_is_off() {
        stop();
        submit(vec![1, 2, 3]);
        assert!(runtime().latest.lock().unwrap().is_none());
    }

    #[test]
    fn layout_matches_the_camera_dll() {
        assert_eq!(HEADER_BYTES, 64);
        assert_eq!(TOTAL_BYTES, 64 + 1024 * 1024 * 4);
        assert_eq!(MAGIC.to_le_bytes(), *b"JBWC");
    }
}
