//! Low-wakeup macOS focused-application keyboard and paste recorder.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use core_foundation::runloop::{CFRunLoop, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    EventField,
};
use foreign_types::ForeignTypeRef;
use objc2::rc::{Retained, autoreleasepool};
use objc2::{ClassType, msg_send};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSWorkspace};
use serde_json::{Value, json};

use crate::event::{Event, EventType, KeyData, PasteData};

const COMMAND_FLAG: u64 = 0x0010_0000;
const VIRTUAL_KEY_V: u16 = 9;
const MAX_UNICODE_UNITS_PER_KEY: usize = 64;
const WRITER_CAPACITY: usize = 64 * 1024;
const ACTIVE_FLUSH_INTERVAL: Duration = Duration::from_secs(2);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGEventKeyboardGetUnicodeString(
        event: core_graphics::sys::CGEventRef,
        max_string_length: usize,
        actual_string_length: *mut usize,
        unicode_string: *mut u16,
    );
}

#[derive(Clone, Debug)]
pub struct RecorderConfig {
    pub output: PathBuf,
    pub duration: Option<Duration>,
    pub request_permissions: bool,
}

#[derive(Debug)]
enum InputMessage {
    Key {
        time_ns: u64,
        keycode: u16,
        flags: u64,
        text: Option<String>,
    },
    TapDisabled {
        time_ns: u64,
        reason: &'static str,
    },
    Stop,
}

struct EventWriter {
    writer: BufWriter<File>,
    next_id: u64,
    last_time_ns: u64,
    last_flush: Instant,
}

impl EventWriter {
    fn create(path: &Path) -> Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let file = File::create(path)
            .with_context(|| format!("failed to create recorder output {}", path.display()))?;
        Ok(Self {
            writer: BufWriter::with_capacity(WRITER_CAPACITY, file),
            next_id: 1,
            last_time_ns: 0,
            last_flush: Instant::now(),
        })
    }

    fn emit(
        &mut self,
        time_ns: u64,
        kind: EventType,
        app: Option<String>,
        data: Value,
    ) -> Result<u64> {
        let time_ns = time_ns.max(self.last_time_ns);
        self.last_time_ns = time_ns;
        let id = self.next_id;
        let event = Event {
            id,
            time_ns,
            kind,
            app,
            data,
        };
        self.next_id += 1;
        serde_json::to_writer(&mut self.writer, &event)?;
        self.writer.write_all(b"\n")?;
        if self.last_flush.elapsed() >= ACTIVE_FLUSH_INTERVAL {
            self.flush()?;
        }
        Ok(id)
    }

    fn flush(&mut self) -> Result<()> {
        self.writer.flush()?;
        self.last_flush = Instant::now();
        Ok(())
    }
}

pub fn record(config: RecorderConfig) -> Result<()> {
    let clock = Arc::new(Instant::now());
    let stop = Arc::new(AtomicBool::new(false));

    let mut input_trusted = unsafe { CGPreflightListenEventAccess() };
    if !input_trusted && config.request_permissions {
        let _ = unsafe { CGRequestListenEventAccess() };
        input_trusted = unsafe { CGPreflightListenEventAccess() };
    }

    let (input_tx, input_rx) = mpsc::channel();
    let worker_clock = clock.clone();
    let worker_config = config.clone();
    let worker = thread::spawn(move || {
        recorder_worker(worker_config, worker_clock, input_rx, input_trusted)
    });

    let callback_clock = clock.clone();
    let callback_tx = input_tx.clone();
    let tap = CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::ListenOnly,
        vec![CGEventType::KeyDown],
        move |_proxy, event_type, event: &CGEvent| {
            let time_ns = monotonic_ns(&callback_clock);
            match event_type {
                CGEventType::KeyDown => {
                    let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                    let _ = callback_tx.send(InputMessage::Key {
                        time_ns,
                        keycode: keycode.clamp(0, u16::MAX as i64) as u16,
                        flags: event.get_flags().bits(),
                        text: unicode_text(event),
                    });
                }
                CGEventType::TapDisabledByTimeout => {
                    let _ = callback_tx.send(InputMessage::TapDisabled {
                        time_ns,
                        reason: "event tap disabled by timeout",
                    });
                }
                CGEventType::TapDisabledByUserInput => {
                    let _ = callback_tx.send(InputMessage::TapDisabled {
                        time_ns,
                        reason: "event tap disabled by user input",
                    });
                }
                _ => {}
            }
            None
        },
    )
    .ok();

    let run_loop = CFRunLoop::get_current();
    let source = match tap.as_ref() {
        Some(tap) => {
            let source = tap
                .mach_port
                .create_runloop_source(0)
                .map_err(|_| anyhow!("failed to create event-tap run-loop source"))?;
            unsafe { run_loop.add_source(&source, kCFRunLoopCommonModes) };
            tap.enable();
            Some(source)
        }
        None => {
            let _ = input_tx.send(InputMessage::TapDisabled {
                time_ns: monotonic_ns(&clock),
                reason: "keyboard event tap unavailable; grant Input Monitoring permission",
            });
            None
        }
    };

    install_signal_handler(stop.clone(), run_loop.clone())?;
    if let Some(duration) = config.duration {
        thread::spawn(move || {
            thread::sleep(duration);
            request_stop();
        });
    }

    eprintln!(
        "recording focused-app keyboard and Command-V paste evidence to {} (press Ctrl-C to stop)",
        config.output.display()
    );
    if !input_trusted {
        if config.request_permissions {
            eprintln!(
                "warning: Input Monitoring approval was requested; enable it in System Settings, then restart the recorder"
            );
        } else {
            eprintln!("warning: Input Monitoring is not authorized");
        }
    }

    let _source = source;
    if !stop.load(Ordering::SeqCst) && tap.is_some() {
        CFRunLoop::run_current();
    }
    let _ = input_tx.send(InputMessage::Stop);
    worker
        .join()
        .map_err(|_| anyhow!("recorder worker panicked"))??;
    close_signal_pipe();
    eprintln!("recording stopped");
    Ok(())
}

fn recorder_worker(
    config: RecorderConfig,
    clock: Arc<Instant>,
    input_rx: Receiver<InputMessage>,
    input_trusted: bool,
) -> Result<()> {
    let mut writer = EventWriter::create(&config.output)?;
    let mut current_app = frontmost_bundle_id();
    let mut seen_failures = HashSet::new();
    writer.emit(
        monotonic_ns(&clock),
        EventType::RecorderStarted,
        current_app.clone(),
        json!({
            "format_version": 3,
            "input_monitoring_trusted": input_trusted,
            "captures_document_text": false,
            "clipboard_capture": "command_v_only",
            "idle_polling": false
        }),
    )?;
    writer.emit(
        monotonic_ns(&clock),
        EventType::FocusChanged,
        current_app.clone(),
        json!({}),
    )?;
    writer.flush()?;

    while let Ok(message) = input_rx.recv() {
        match message {
            InputMessage::Key {
                time_ns,
                keycode,
                flags,
                text,
            } => {
                update_focus(&mut writer, &clock, &mut current_app)?;
                let key_event_id = writer.emit(
                    time_ns,
                    EventType::KeyDown,
                    current_app.clone(),
                    serde_json::to_value(KeyData {
                        keycode,
                        flags,
                        text,
                        key: key_name(keycode).map(str::to_owned),
                    })?,
                )?;
                if is_paste_shortcut(keycode, flags) {
                    capture_paste(
                        &mut writer,
                        &clock,
                        &current_app,
                        key_event_id,
                        &mut seen_failures,
                    )?;
                }
            }
            InputMessage::TapDisabled { time_ns, reason } => {
                if seen_failures.insert(reason) {
                    writer.emit(
                        time_ns,
                        EventType::ObservationFailed,
                        current_app.clone(),
                        json!({ "message": reason }),
                    )?;
                }
            }
            InputMessage::Stop => break,
        }
    }

    update_focus(&mut writer, &clock, &mut current_app)?;
    writer.emit(
        monotonic_ns(&clock),
        EventType::RecorderStopped,
        current_app,
        json!({}),
    )?;
    writer.flush()?;
    Ok(())
}

fn update_focus(
    writer: &mut EventWriter,
    clock: &Instant,
    current_app: &mut Option<String>,
) -> Result<()> {
    let observed = frontmost_bundle_id();
    if observed != *current_app {
        *current_app = observed;
        writer.emit(
            monotonic_ns(clock),
            EventType::FocusChanged,
            current_app.clone(),
            json!({}),
        )?;
    }
    Ok(())
}

fn frontmost_bundle_id() -> Option<String> {
    autoreleasepool(|_| {
        let workspace: Option<Retained<NSWorkspace>> =
            unsafe { msg_send![NSWorkspace::class(), sharedWorkspace] };
        workspace?
            .frontmostApplication()
            .and_then(|app| app.bundleIdentifier())
            .map(|bundle| bundle.to_string())
    })
}

fn capture_paste(
    writer: &mut EventWriter,
    clock: &Instant,
    current_app: &Option<String>,
    trigger_event_id: u64,
    seen_failures: &mut HashSet<&'static str>,
) -> Result<()> {
    let observation = autoreleasepool(|_| {
        let pasteboard: Option<Retained<NSPasteboard>> =
            unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
        let pasteboard = pasteboard?;
        let change_count = pasteboard.changeCount();
        let text = unsafe { pasteboard.stringForType(NSPasteboardTypeString) }
            .map(|value| value.to_string());
        Some((change_count, text))
    });
    let Some((change_count, text)) = observation else {
        let message = "macOS pasteboard is unavailable during Command-V";
        if seen_failures.insert(message) {
            writer.emit(
                monotonic_ns(clock),
                EventType::ObservationFailed,
                current_app.clone(),
                json!({ "message": message }),
            )?;
        }
        return Ok(());
    };
    if let Some(text) = text {
        writer.emit(
            monotonic_ns(clock),
            EventType::Paste,
            current_app.clone(),
            serde_json::to_value(PasteData {
                clipboard_id: format!("clip-{change_count}"),
                text,
                trigger_event_id,
            })?,
        )?;
    }
    Ok(())
}

fn is_paste_shortcut(keycode: u16, flags: u64) -> bool {
    keycode == VIRTUAL_KEY_V && flags & COMMAND_FLAG != 0
}

fn unicode_text(event: &CGEvent) -> Option<String> {
    let mut units = [0_u16; MAX_UNICODE_UNITS_PER_KEY];
    let mut actual_length = 0_usize;
    unsafe {
        CGEventKeyboardGetUnicodeString(
            event.as_ptr(),
            units.len(),
            &mut actual_length,
            units.as_mut_ptr(),
        );
    }
    let length = actual_length.min(units.len());
    if length == 0 {
        return None;
    }
    String::from_utf16(&units[..length])
        .ok()
        .filter(|text| !text.is_empty())
}

fn key_name(keycode: u16) -> Option<&'static str> {
    match keycode {
        36 => Some("Return"),
        48 => Some("Tab"),
        49 => Some("Space"),
        51 => Some("Backspace"),
        53 => Some("Escape"),
        115 => Some("Home"),
        116 => Some("PageUp"),
        117 => Some("ForwardDelete"),
        119 => Some("End"),
        121 => Some("PageDown"),
        123 => Some("LeftArrow"),
        124 => Some("RightArrow"),
        125 => Some("DownArrow"),
        126 => Some("UpArrow"),
        _ => None,
    }
}

fn monotonic_ns(clock: &Instant) -> u64 {
    clock.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

static SIGNAL_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_signal(_: libc::c_int) {
    request_stop();
}

fn request_stop() {
    let fd = SIGNAL_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [1_u8];
        unsafe {
            libc::write(fd, byte.as_ptr().cast(), byte.len());
        }
    }
}

fn install_signal_handler(stop: Arc<AtomicBool>, run_loop: CFRunLoop) -> Result<()> {
    let mut pipe_fds = [-1_i32; 2];
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        bail!("failed to create signal pipe");
    }
    SIGNAL_WRITE_FD.store(pipe_fds[1], Ordering::SeqCst);
    unsafe {
        if libc::signal(
            libc::SIGINT,
            handle_signal as *const () as libc::sighandler_t,
        ) == libc::SIG_ERR
        {
            bail!("failed to install SIGINT handler");
        }
        if libc::signal(
            libc::SIGTERM,
            handle_signal as *const () as libc::sighandler_t,
        ) == libc::SIG_ERR
        {
            bail!("failed to install SIGTERM handler");
        }
    }
    thread::spawn(move || {
        let mut byte = [0_u8];
        loop {
            let read = unsafe { libc::read(pipe_fds[0], byte.as_mut_ptr().cast(), byte.len()) };
            if read > 0 {
                break;
            }
            if read == 0 {
                return;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return;
            }
        }
        stop.store(true, Ordering::SeqCst);
        run_loop.stop();
        unsafe {
            libc::close(pipe_fds[0]);
        }
    });
    Ok(())
}

fn close_signal_pipe() {
    let fd = SIGNAL_WRITE_FD.swap(-1, Ordering::SeqCst);
    if fd >= 0 {
        unsafe {
            libc::close(fd);
        }
    }
}
