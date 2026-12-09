#![cfg_attr(not(test), windows_subsystem = "windows")]

mod controller;
mod controls;
mod editor;
#[cfg(windows)]
mod extract;
mod gallery;
mod i18n;
mod icons;
mod menu;
mod motion;
mod overlay;
#[cfg(windows)]
mod pin;
mod platform;
mod player;
mod preview;
mod settings_view;
mod theme;
mod thumbs;
#[cfg(windows)]
mod toast;
mod trash;
mod tray;
mod window;

use std::{
    cell::RefCell,
    fs,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Entity, WindowHandle};
use gpui_platform::application;
use rapidcap_capture::{
    AppPaths, CaptureCommand, CaptureKind, CaptureState, CaptureTarget, RecordingSession,
    ScreenshotError, SettingsStore, add_clipboard_file, capture_screenshot, save_capture,
    take_frozen, write_clipboard, write_clipboard_bgra, write_clipboard_file,
    write_clipboard_image,
};
// Only Copy text and Pin crop the held frame without saving; both are Windows-only.
#[cfg(windows)]
use rapidcap_capture::take_frozen_crop;

#[cfg(target_os = "macos")]
use crate::window::close_on_exit_request;
use crate::{
    controller::AppController,
    icons::IconAssets,
    overlay::{close_recording_hud, open_recording_hud, open_region_overlay, overlay_key_bindings},
    platform::{
        PlatformEvent, PlatformRuntime, SingleInstance, hide_main_window, hide_recording_frame,
        open_path, outside_update, probe_payload, set_panel_recordable, show_main_window,
        show_recording_frame,
    },
    window::{key_bindings, open_main_window},
};

/// The macOS menu bar, which exists only so Command-W and Command-Q work.
///
/// AppKit gives an application's main menu first refusal on every Command
/// chord, before the key window is offered the event. A GPUI key binding for
/// `cmd-q` alone therefore never fires - the menu swallows the chord and finds
/// nothing to run - and an app with no menu at all cannot be quit or hidden
/// from the keyboard, which is what happened here. Naming the two actions in a
/// menu is what wires the chords up, and it also puts them somewhere a user can
/// find them.
///
/// Windows has no such menu and gets its close from Alt+F4, so this is
/// macOS-only rather than a shared surface with an empty implementation.
#[cfg(target_os = "macos")]
fn install_app_menu(cx: &mut App, controller: &gpui::Entity<AppController>) {
    cx.on_action(|_: &window::HidePanelAction, _cx| hide_main_window());
    let quit = controller.clone();
    cx.on_action(move |_: &window::QuitAction, cx| close_on_exit_request(&quit, cx));
    cx.set_menus([gpui::Menu {
        name: "RapidCap".into(),
        items: vec![
            gpui::MenuItem::action(i18n::t("Hide RapidCap"), window::HidePanelAction),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action(i18n::t("Quit RapidCap"), window::QuitAction),
        ],
        disabled: false,
    }]);
}

#[cfg(not(target_os = "macos"))]
fn install_app_menu(_cx: &mut App, _controller: &gpui::Entity<AppController>) {}

enum RecordingControl {
    Stop,
    Pause,
    Resume,
    /// Throw the take away: kill FFmpeg and delete every segment.
    Discard,
    /// End the countdown early and start the session now.
    StartNow,
}

fn main() -> anyhow::Result<()> {
    let paths = AppPaths::discover()?;
    if std::env::args_os().any(|argument| argument == "--probe") {
        println!("{}", probe_payload(&paths.capture_root));
        return Ok(());
    }

    let Some(_instance) = SingleInstance::acquire()? else {
        return Ok(());
    };
    fs::create_dir_all(&paths.log_dir)?;
    fs::create_dir_all(&paths.capture_root)?;
    prune_logs(&paths.log_dir, 7)?;
    install_crash_log(&paths.log_dir);

    let file = tracing_appender::rolling::daily(&paths.log_dir, "rapidcap.log");
    let (writer, _log_guard) = tracing_appender::non_blocking(file);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .try_init()
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    let settings = SettingsStore::new(paths.settings_file.clone()).load()?;
    tracing::info!(
        schema_version = settings.schema_version,
        output = %paths.capture_root.display(),
        since_process_created_ms = since_process_created_ms(),
        "RapidCap startup"
    );

    let silent = std::env::args_os().any(|argument| argument == "--silent");
    application().with_assets(IconAssets).run(move |cx: &mut App| {
        // Mac only, before any window: the first frame would lay out in the
        // system face.
        #[cfg(target_os = "macos")]
        if let Err(error) = theme::load_fonts(cx) {
            tracing::warn!(%error, "bundled Inter failed to load; falling back to the system UI font");
        }
        // After the fonts load, before any window: Windows 10 has no Segoe UI
        // Variable, so this picks Segoe UI there.
        theme::pick_ui_font(cx);
        let mut bindings = key_bindings();
        bindings.extend(overlay_key_bindings());
        bindings.extend(preview::key_bindings());
        cx.bind_keys(bindings);
        let settings_copy_on_esc = settings.screenshot.copy_on_esc;
        let controller = cx.new(|_| AppController::new(settings, paths));
        // The preview reads Esc's setting from a global, kept in step here.
        cx.set_global(preview::EscCopies(settings_copy_on_esc));
        cx.observe(&controller, |controller, cx| {
            let copies = controller.read(cx).settings().screenshot.copy_on_esc;
            if cx.try_global::<preview::EscCopies>().is_none_or(|global| global.0 != copies) {
                cx.set_global(preview::EscCopies(copies));
            }
        })
        .detach();
        install_app_menu(cx, &controller);
        editor::install(cx, &controller);
        trash::install(cx, &controller);
        let recording_stop = Arc::new(Mutex::new(None::<mpsc::Sender<RecordingControl>>));
        let recording_hud = Rc::new(RefCell::new(None));
        // Bumped by every delayed-still countdown; see that arm.
        let still_countdown = Rc::new(std::cell::Cell::new(0u64));
        let main_window = open_main_window_when_ready(cx, &controller, !silent);
        let recording_window = main_window;
        // RAPIDCAP_SCREEN=settings|gallery|preview:<file>|editor:<file> opens
        // straight on that screen, so a screenshot of each one can be taken
        // without clicking through the app.
        let start = std::env::var("RAPIDCAP_SCREEN").unwrap_or_default();
        let start_screen = match start.as_str() {
            "settings" => Some(window::Screen::Settings),
            "gallery" => Some(window::Screen::Gallery),
            _ => None,
        };
        if let Some(screen) = start_screen {
            let _ = main_window.update(cx, |view, window, cx| view.show(screen, window, cx));
        }
        if let Some(file) = start.strip_prefix("preview:") {
            let thumb_dir = controller.read(cx).paths().thumb_dir.clone();
            if let Err(error) = preview::open_preview(cx, Path::new(file), &thumb_dir) {
                tracing::error!(%error, "RAPIDCAP_SCREEN preview");
            }
        }
        if let Some(file) = start.strip_prefix("editor:")
            && let Err(error) = editor::open_editor(Path::new(file), cx)
        {
            tracing::error!(%error, "RAPIDCAP_SCREEN editor");
        }
        cx.subscribe(&controller, {
            let recording_stop = recording_stop.clone();
            let recording_hud = recording_hud.clone();
            move |controller, command, cx| match command {
                CaptureCommand::CaptureRegion
                | CaptureCommand::CaptureActiveWindow
                | CaptureCommand::ToggleVideo
                | CaptureCommand::ToggleGif
                | CaptureCommand::CopyText
                | CaptureCommand::Pin
                | CaptureCommand::Measure
                    if matches!(controller.read(cx).state(), CaptureState::Selecting(_)) =>
                {
                    open_selection(cx, controller.clone(), main_window);
                }
                CaptureCommand::ToggleVideo | CaptureCommand::ToggleGif
                    if matches!(controller.read(cx).state(), CaptureState::Finalizing(_)) =>
                {
                    if let Some(sender) = recording_stop.lock().unwrap().take() {
                        let _ = sender.send(RecordingControl::Stop);
                    }
                }
                CaptureCommand::SkipCountdown => {
                    if let Some(sender) = recording_stop.lock().unwrap().as_ref() {
                        let _ = sender.send(RecordingControl::StartNow);
                    }
                }
                // No rectangle yet, or its display is gone: the overlay asks.
                CaptureCommand::RepeatArea
                    if matches!(controller.read(cx).state(), CaptureState::Selecting(_))
                        && controller
                            .read(cx)
                            .settings()
                            .last_region
                            .as_ref()
                            .and_then(platform::recall_region)
                            .is_none() =>
                {
                    open_selection(cx, controller.clone(), main_window);
                }
                CaptureCommand::TogglePause => {
                    if let Some(sender) = recording_stop.lock().unwrap().as_ref() {
                        let control = if matches!(controller.read(cx).state(), CaptureState::Paused(_)) {
                            RecordingControl::Pause
                        } else {
                            RecordingControl::Resume
                        };
                        let _ = sender.send(control);
                    }
                }
                CaptureCommand::ToggleVideo | CaptureCommand::ToggleGif
                    if matches!(controller.read(cx).state(), CaptureState::Idle) =>
                {
                    // Only a countdown or a selection ends here, never a
                    // take. After Start now the session may already be up:
                    // Discard throws it away instead of saving it.
                    if let Some(sender) = recording_stop.lock().unwrap().take() {
                        let _ = sender.send(RecordingControl::Discard);
                    }
                    close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                    outside_update(cx, || {
                        hide_recording_frame();
                        show_main_window();
                    });
                    let _ = main_window.update(cx, |_view, window, _cx| {
                        window.activate_window();
                    });
                }
                CaptureCommand::Cancel => {
                    // A cancelled still countdown never reaches the save that
                    // puts Preview and Editor back into screen sharing.
                    #[cfg(target_os = "macos")]
                    platform::restore_windows_to_capture();
                    // Only a countdown or a selection ends here, never a
                    // take. After Start now the session may already be up:
                    // Discard throws it away instead of saving it.
                    if let Some(sender) = recording_stop.lock().unwrap().take() {
                        let _ = sender.send(RecordingControl::Discard);
                    }
                    close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                    outside_update(cx, || {
                        hide_recording_frame();
                        show_main_window();
                    });
                    let _ = main_window.update(cx, |_view, window, _cx| {
                        window.activate_window();
                    });
                }
                CaptureCommand::CaptureDisplay
                | CaptureCommand::CaptureWindowUnderPointer
                | CaptureCommand::RepeatArea
                    if matches!(controller.read(cx).state(), CaptureState::Selecting(_)) =>
                {
                    let target = match command {
                        // The guard above opened the overlay when this is None.
                        CaptureCommand::RepeatArea => controller
                            .read(cx)
                            .settings()
                            .last_region
                            .as_ref()
                            .and_then(platform::recall_region)
                            .map(CaptureTarget::Region)
                            .ok_or_else(|| anyhow::anyhow!("no area to repeat")),
                        _ => platform::pointer_target(*command),
                    };
                    match target {
                        Ok(target) => {
                            let screenshot = matches!(
                                controller.read(cx).state(),
                                CaptureState::Selecting(
                                    CaptureKind::RegionScreenshot
                                        | CaptureKind::ActiveWindowScreenshot
                                )
                            );
                            // The selection is over: its overlay must not be
                            // hidden for the grab and then shown again.
                            overlay::close_region_overlays(cx);
                            // macOS grabs live, after this: cut Preview and
                            // Editor out of it until the screenshot is saved.
                            #[cfg(target_os = "macos")]
                            if screenshot {
                                platform::hide_windows_from_capture();
                            }
                            #[cfg(not(any(windows, target_os = "macos")))]
                            let _ = screenshot;
                            // Outside this update: hiding and re-showing the
                            // windows sends messages GPUI has to handle.
                            cx.spawn(async move |cx| {
                                // Both read monitor pixels, so a panel, Preview or
                                // Editor over the target would land in the shot:
                                // grab now, with every RapidCap window hidden, and
                                // the capture crops this grab.
                                #[cfg(windows)]
                                {
                                    let (CaptureTarget::Region(region)
                                    | CaptureTarget::Window { region, .. }) = &target;
                                    let hidden = overlay::hide_for_freeze();
                                    let grabbed = rapidcap_capture::freeze_screen(region, !hidden.is_empty());
                                    overlay::reminimize(&hidden);
                                    match grabbed {
                                        Ok(frame) => rapidcap_capture::hold_frozen(Arc::new(
                                            rapidcap_capture::FrozenScreen::new(region.clone(), frame),
                                        )),
                                        // A live capture now would see the windows
                                        // just shown again, so the shot fails instead.
                                        Err(error) if screenshot => {
                                            tracing::error!(%error, "grab under pointer");
                                            let _ = controller.update(cx, |controller, cx| {
                                                controller.dispatch(CaptureCommand::Cancel, cx)
                                            });
                                            return;
                                        }
                                        Err(error) => tracing::warn!(%error, "grab under pointer"),
                                    }
                                }
                                // Both grab monitor pixels, not the window, so a
                                // panel over the target would land in the shot.
                                hide_main_window();
                                controller.update(cx, |controller, cx| {
                                    controller.set_target(target, cx)
                                });
                            })
                            .detach();
                        }
                        Err(error) => {
                            tracing::error!(%error, ?command, "find capture under pointer");
                            let _ = controller.update(cx, |controller, cx| {
                                controller.dispatch(CaptureCommand::Cancel, cx)
                            });
                        }
                    }
                }
                // The controller re-emits the target right after this, and the
                // countdown and the new session start from that, so all that is
                // left here is to throw the running take away.
                CaptureCommand::Restart => {
                    if let Some(sender) = recording_stop.lock().unwrap().take() {
                        let _ = sender.send(RecordingControl::Discard);
                    }
                }
                CaptureCommand::Discard => {
                    if let Some(sender) = recording_stop.lock().unwrap().take() {
                        let _ = sender.send(RecordingControl::Discard);
                    }
                    close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                    outside_update(cx, || {
                        hide_recording_frame();
                        show_main_window();
                    });
                    let _ = main_window.update(cx, |_view, window, _cx| {
                        window.activate_window();
                    });
                }
                _ => {}
            }
        })
        .detach();
        cx.subscribe(&controller, {
            let recording_stop = recording_stop.clone();
            let recording_hud = recording_hud.clone();
            move |controller, target: &CaptureTarget, cx| {
            let state = controller.read(cx).state().clone();
            let (settings, paths) = controller.read_with(cx, |controller, _| {
                (controller.settings().clone(), controller.paths().clone())
            });
            let target = target.clone();
            match state {
                CaptureState::Finalizing(
                    CaptureKind::RegionScreenshot | CaptureKind::ActiveWindowScreenshot,
                ) => {
                    let mouse_up = Instant::now();
                    let task = cx.background_executor().spawn(async move {
                        let copies = settings.screenshot.copies();
                        // The frozen frame was grabbed before the overlay
                        // opened, so there is nothing to wait for. The live
                        // fallback waits 40 ms (over two 60 Hz frames) so DWM
                        // presents the desktop without the overlay.
                        let grab = take_frozen(&target);
                        let frozen = grab.is_some();
                        // Pixels go on the clipboard first, the file after:
                        // a failed save still leaves the shot pasteable.
                        // Clipboard sequence of the early image-only write.
                        let mut sequence = None;
                        let mut clipboard_ms = None;
                        let mut dib_ms = None;
                        // The grab is BGRA, the clipboard's own layout: it
                        // goes on before the RGBA crop the file needs.
                        if copies && let Some((screen, local)) = &grab {
                            let started = Instant::now();
                            match write_clipboard_bgra(screen.grid(), local) {
                                Ok(number) => sequence = Some(number),
                                Err(error) => tracing::warn!(%error, "early clipboard image write failed"),
                            }
                            dib_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                            clipboard_ms = Some(mouse_up.elapsed().as_millis());
                        }
                        let cropping = Instant::now();
                        let frame = match grab.and_then(|(screen, local)| screen.grid().crop_rgba(local)) {
                            Some(frame) => frame,
                            None => {
                                std::thread::sleep(Duration::from_millis(40));
                                capture_screenshot(&target).map_err(ScreenshotError::from)?
                            }
                        };
                        let crop_ms = cropping.elapsed().as_secs_f64() * 1000.0;
                        let (width, height) = (frame.width, frame.height);
                        if copies && !frozen {
                            match write_clipboard_image(&frame.rgba, frame.width, frame.height) {
                                Ok(number) => sequence = Some(number),
                                Err(error) => tracing::warn!(%error, "early clipboard image write failed"),
                            }
                            clipboard_ms = Some(mouse_up.elapsed().as_millis());
                        }
                        let saved = save_capture(frame, &target, &settings, &paths)?;
                        let saved_ms = mouse_up.elapsed().as_millis();
                        let adding = Instant::now();
                        // Off means the file is the whole result, and the
                        // well reads "Saved" rather than "Copied" - which is
                        // what a `false` here already produces.
                        let copied = copies
                            && match sequence {
                                // The pixels are already on the clipboard; a
                                // failed file add loses only the file formats.
                                Some(token) => match add_clipboard_file(&saved, token) {
                                    Ok(_) => true,
                                    // Windows already holds the pixels from the
                                    // early write; macOS made no early write,
                                    // so this failure is the whole copy.
                                    Err(error) => {
                                        tracing::warn!(%error, path = %saved.path.display(), "clipboard file add failed after screenshot save");
                                        cfg!(windows)
                                    }
                                },
                                None => match write_clipboard(&saved) {
                                    Ok(()) => true,
                                    Err(error) => {
                                        tracing::warn!(%error, path = %saved.path.display(), "clipboard write failed after screenshot save");
                                        false
                                    }
                                },
                            };
                        if clipboard_ms.is_none() && copied {
                            clipboard_ms = Some(mouse_up.elapsed().as_millis());
                        }
                        tracing::info!(
                            frozen,
                            width,
                            height,
                            bytes = u64::from(width) * u64::from(height) * 4,
                            crop_ms,
                            dib_ms = ?dib_ms,
                            add_file_ms = adding.elapsed().as_secs_f64() * 1000.0,
                            mouse_up_to_clipboard_ms = ?clipboard_ms,
                            mouse_up_to_saved_ms = saved_ms,
                            "screenshot timings"
                        );
                        Ok((saved, copied))
                    });
                    cx.spawn(async move |cx| {
                        let (result, copied) = match task.await {
                            Ok((saved, copied)) => (Ok(saved), copied),
                            Err(error) => (Err(error), false),
                        };
                        controller.update(cx, |controller, cx| {
                            controller.finish_screenshot(result, copied, cx)
                        });
                        #[cfg(target_os = "macos")]
                        platform::restore_windows_to_capture();
                        // Opening the overlay minimised the panel, and
                        // `activate_window` only raises and focuses - it cannot
                        // un-minimise. Without this the panel simply never came
                        // back after a screenshot.
                        show_main_window();
                        let _ = recording_window.update(cx, |_view, window, _cx| {
                            window.activate_window();
                        });
                        cx.update(|cx| cx.activate(true));
                    })
                    .detach();
                }
                #[cfg(windows)]
                CaptureState::Finalizing(kind @ (CaptureKind::Text | CaptureKind::Pin)) => {
                    let (CaptureTarget::Region(region) | CaptureTarget::Window { region, .. }) = &target;
                    let region = region.clone();
                    // The clipboard as the user left it at mouse-up: a copy
                    // made while OCR runs is theirs to keep.
                    let since = rapidcap_capture::clipboard_sequence();
                    let pin_path = match kind {
                        CaptureKind::Pin => match pin::new_copy_path(cx) {
                            Ok(path) => Some(path),
                            Err(error) => {
                                controller.update(cx, |controller, cx| {
                                    controller.finish_quiet(Err(error.to_string()), cx)
                                });
                                outside_update(cx, show_main_window);
                                return;
                            }
                        },
                        _ => None,
                    };
                    let task = cx.background_executor().spawn(async move {
                        let frame = match take_frozen_crop(&target) {
                            Some(frame) => frame,
                            None => {
                                std::thread::sleep(Duration::from_millis(40));
                                capture_screenshot(&target).map_err(|error| error.to_string())?
                            }
                        };
                        let Some(path) = pin_path else {
                            return extract::copy_text(&frame, since).map(Extracted::Text);
                        };
                        image::save_buffer(
                            &path,
                            &frame.rgba,
                            frame.width,
                            frame.height,
                            image::ColorType::Rgba8,
                        )
                        .map_err(|error| error.to_string())?;
                        Ok(Extracted::Pin(path, frame.width, frame.height))
                    });
                    cx.spawn(async move |cx| {
                        let result = task.await;
                        // The overlay minimised the panel. Restore it before
                        // a pin opens, so the pin ends up with the focus.
                        show_main_window();
                        cx.update(|cx| {
                            let result = match result {
                                Ok(Extracted::Text(copied)) => {
                                    extract::announce(cx, &copied);
                                    Ok(())
                                }
                                Ok(Extracted::Pin(path, width, height)) => {
                                    pin::open_pin(cx, path, width, height, Some(&region))
                                        .map_err(|error| error.to_string())
                                }
                                Err(error) => Err(error),
                            };
                            controller.update(cx, |controller, cx| {
                                controller.finish_quiet(result, cx)
                            });
                        });
                    })
                    .detach();
                }
                // The GPUI macOS build has no OCR or pin window; the Mac app
                // does both natively.
                #[cfg(not(windows))]
                CaptureState::Finalizing(CaptureKind::Text | CaptureKind::Pin) => {
                    controller.update(cx, |controller, cx| {
                        controller.finish_quiet(Err("not available in this build".into()), cx)
                    });
                    show_main_window();
                }
                // A delayed still: the same HUD countdown as video, then the
                // normal screenshot path on a fresh grab.
                CaptureState::Countdown(
                    kind @ (CaptureKind::RegionScreenshot | CaptureKind::ActiveWindowScreenshot),
                    seconds,
                ) => {
                    // The frame frozen before the overlay is the moment the user
                    // asked to wait past.
                    rapidcap_capture::release_frozen();
                    close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                    let (CaptureTarget::Region(region) | CaptureTarget::Window { region, .. }) =
                        &target;
                    let region = region.clone();
                    outside_update(cx, move || {
                        hide_recording_frame();
                        show_recording_frame(&region, theme::FRAME);
                    });
                    match open_recording_hud(cx, controller.clone(), target.clone()) {
                        Ok(handle) => *recording_hud.borrow_mut() = Some(handle),
                        Err(error) => {
                            tracing::error!(%error, "open countdown HUD");
                            outside_update(cx, hide_recording_frame);
                            let _ = controller.update(cx, |controller, cx| {
                                controller.dispatch(CaptureCommand::Cancel, cx)
                            });
                            return;
                        }
                    }
                    cx.activate(true);
                    // This countdown's ticket. A later one bumps it, so a stale
                    // worker cannot close the new HUD, take its sender or shoot.
                    let ticket = still_countdown.get() + 1;
                    still_countdown.set(ticket);
                    let (stop_sender, stop_receiver) = mpsc::channel();
                    *recording_stop.lock().unwrap() = Some(stop_sender);
                    let wait = cx.background_executor().spawn(async move {
                        matches!(
                            stop_receiver.recv_timeout(Duration::from_secs(u64::from(seconds))),
                            Ok(RecordingControl::StartNow) | Err(mpsc::RecvTimeoutError::Timeout)
                        )
                    });
                    let recording_stop = recording_stop.clone();
                    let recording_hud = recording_hud.clone();
                    let still_countdown = still_countdown.clone();
                    cx.spawn(async move |cx| {
                        if !wait.await {
                            return;
                        }
                        let current = cx.update(|cx| {
                            let current = still_countdown.get() == ticket
                                && matches!(
                                    controller.read(cx).state(),
                                    CaptureState::Countdown(active, _) if *active == kind
                                );
                            if current {
                                recording_stop.lock().unwrap().take();
                                close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                            }
                            current
                        });
                        if !current {
                            return;
                        }
                        // From here to the grab, outside any update: hiding and
                        // re-showing windows sends messages GPUI has to handle.
                        hide_recording_frame();
                        // Grab now, the way the pointer commands do: with every
                        // RapidCap window hidden, across every monitor the
                        // selection spans.
                        #[cfg(windows)]
                        {
                            let (CaptureTarget::Region(region)
                            | CaptureTarget::Window { region, .. }) = &target;
                            let hidden = overlay::hide_for_freeze();
                            let grabbed = rapidcap_capture::freeze_screen(region, !hidden.is_empty());
                            overlay::reminimize(&hidden);
                            match grabbed {
                                Ok(frame) => rapidcap_capture::hold_frozen(Arc::new(
                                    rapidcap_capture::FrozenScreen::new(region.clone(), frame),
                                )),
                                // A live grab now would see the windows just
                                // shown again, or miss a monitor: fail instead.
                                Err(error) => {
                                    tracing::error!(%error, "delayed still grab");
                                    controller.update(cx, |controller, cx| {
                                        controller.finish_quiet(Err(error.to_string()), cx)
                                    });
                                    show_main_window();
                                    return;
                                }
                            }
                        }
                        controller.update(cx, |controller, cx| {
                            controller.begin_still(kind, cx);
                            cx.emit(target);
                        });
                    })
                    .detach();
                }
                CaptureState::Countdown(kind @ (CaptureKind::Video | CaptureKind::Gif), seconds) => {
                    // Read now, not when the take ends: the pair has to be
                    // symmetric even if the setting is flipped mid-recording.
                    let hide_panel = settings.hide_panel_while_capturing;
                    close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                    let (CaptureTarget::Region(region) | CaptureTarget::Window { region, .. }) =
                        &target;
                    let region = region.clone();
                    outside_update(cx, move || {
                        hide_recording_frame();
                        show_recording_frame(&region, theme::FRAME);
                    });
                    match open_recording_hud(cx, controller.clone(), target.clone()) {
                        Ok(handle) => *recording_hud.borrow_mut() = Some(handle),
                        Err(error) => {
                            tracing::error!(%error, "open recording HUD");
                            outside_update(cx, hide_recording_frame);
                            let _ = controller.update(cx, |controller, cx| {
                                controller.dispatch(CaptureCommand::Cancel, cx)
                            });
                            return;
                        }
                    }
                    outside_update(cx, move || stow_panel(hide_panel));
                    cx.activate(true);
                    let (stop_sender, stop_receiver) = mpsc::channel();
                    *recording_stop.lock().unwrap() = Some(stop_sender);
                    let (started_sender, started_receiver) = async_channel::bounded(1);
                    let task = cx.background_executor().spawn(async move {
                        match stop_receiver.recv_timeout(Duration::from_secs(u64::from(seconds))) {
                            Ok(RecordingControl::StartNow) => {}
                            Ok(_) => return Ok(None),
                            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                        }
                        let mut session = match RecordingSession::start(kind, &target, &settings, &paths)
                        {
                            Ok(session) => session,
                            Err(error) => {
                                let _ = started_sender.send_blocking(Err(error.clone()));
                                return Err(error);
                            }
                        };
                        let _ = started_sender.send_blocking(Ok(()));
                        loop {
                            match stop_receiver.recv() {
                                Ok(RecordingControl::Pause) => session.pause()?,
                                Ok(RecordingControl::Resume) => session.resume()?,
                                Ok(RecordingControl::StartNow) => {}
                                Ok(RecordingControl::Stop) | Err(_) => break session.stop().map(Some),
                                // Nothing here is worth failing over: the take
                                // is unwanted, and a restart's new session may
                                // already own the HUD this result would close.
                                Ok(RecordingControl::Discard) => {
                                    if let Err(error) = session.cancel() {
                                        tracing::warn!(%error, "discard recording");
                                    }
                                    break Ok(None);
                                }
                            }
                        }
                    });
                    let recording_stop = recording_stop.clone();
                            let recording_hud = recording_hud.clone();
                    cx.spawn(async move |cx| {
                        match started_receiver.recv().await {
                            Ok(Ok(())) => controller.update(cx, |controller, cx| {
                                controller.begin_recording(kind, cx)
                            }),
                            Ok(Err(error)) => {
                                controller.update(cx, |controller, cx| {
                                    controller.finish_recording(Err(error), false, cx)
                                });
                                hide_recording_frame();
                                close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                                restore_panel(hide_panel);
                                return;
                            }
                            Err(_) => {
                                hide_recording_frame();
                                close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                                restore_panel(hide_panel);
                                return;
                            }
                        }
                        // `None` is a discarded take. Delete has already closed
                        // the HUD and Restart has opened the next one, so there
                        // is nothing left for this task to touch.
                        let result = match task.await {
                            Ok(Some(path)) => Ok(path),
                            Ok(None) => return,
                            Err(error) => Err(error),
                        };
                        // A finished recording belongs on the clipboard for the
                        // same reason a screenshot does: the next thing you do
                        // with it is paste it somewhere.
                        let copied = match &result {
                            Ok(path) => match write_clipboard_file(path) {
                                Ok(()) => true,
                                Err(error) => {
                                    tracing::warn!(%error, path = %path.display(), "clipboard write failed after recording save");
                                    false
                                }
                            },
                            Err(_) => false,
                        };
                        recording_stop.lock().unwrap().take();
                        controller.update(cx, |controller, cx| {
                            controller.finish_recording(result, copied, cx)
                        });
                        hide_recording_frame();
                        close_recording_hud(&mut recording_hud.borrow_mut(), cx);
                        restore_panel(hide_panel);
                        let _ = recording_window.update(cx, |_view, window, _cx| {
                            window.activate_window();
                        });
                    })
                    .detach();
                }
                _ => {}
            }
            }
        })
        .detach();
        // Saved rebinds go into the table before the runtime registers it.
        platform::apply_saved_shortcuts(&controller.read(cx).settings().shortcuts);
        #[cfg(windows)]
        toast::install(cx, controller.clone());
        #[cfg(windows)]
        pin::install(cx, controller.read(cx).paths().temp_dir.clone());
        #[cfg(windows)]
        {
            let temp_dir = controller.read(cx).paths().temp_dir.clone();
            std::thread::spawn(move || {
                sweep_parts(&temp_dir);
                warm_grab();
            });
        }
        let runtime = match PlatformRuntime::start() {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::error!(%error, "start RapidCap Windows integration");
                cx.quit();
                return;
            }
        };
        let events = runtime.receiver();
        // Read before the runtime moves into the global. A chord another app
        // owns fails silently at the OS level, so the panel's cards and the
        // settings screen's hotkey list are the only places the user can find
        // out - and both read it off the controller, which is why it is handed
        // over rather than kept here.
        let unavailable = runtime.unavailable_hotkeys();
        runtime.set_capture_root(controller.read(cx).paths().capture_root.clone());
        cx.set_global(runtime);
        if !unavailable.is_empty() {
            controller.update(cx, |controller, cx| {
                controller.set_unavailable_hotkeys(unavailable, cx)
            });
        }
        // The tray is the only RapidCap surface on screen while the panel is
        // minimised and the HUD sits over some other part of the display, so it
        // has to carry the capture state rather than stay a static badge. The
        // same push holds pause/restart/stop chords only while recording.
        // "Show clicks": the mouse hook lives exactly as long as a video or GIF
        // is actively recording, and goes when it pauses or stops.
        #[cfg(windows)]
        cx.observe(&controller, |controller, _cx| {
            let controller = controller.read(_cx);
            platform::set_click_rings(
                controller.settings().show_clicks
                    && matches!(
                        controller.state(),
                        CaptureState::Recording(CaptureKind::Video | CaptureKind::Gif)
                    ),
            );
        })
        .detach();
        cx.observe(&controller, |controller, cx| {
            let state = controller.read(cx).state().clone();
            let runtime = cx.global::<PlatformRuntime>();
            if runtime.show_capture_state(&state) {
                let unavailable = runtime.unavailable_hotkeys();
                controller.update(cx, |controller, cx| {
                    controller.set_unavailable_hotkeys(unavailable, cx)
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Ok(event) = events.recv().await {
                match event {
                    PlatformEvent::Capture(command) => {
                        controller.update(cx, |controller, cx| {
                            let _ = controller.dispatch(command, cx);
                        });
                    }
                    PlatformEvent::Show => {
                        // The panel is hidden with `ShowWindow(SW_HIDE)`, and
                        // `activate_window` cannot bring back a window that is
                        // not visible - that is why "Show" in the tray menu did
                        // nothing at all.
                        show_main_window();
                        let _ = main_window.update(cx, |_view, window, _cx| {
                            window.activate_window();
                        });
                        cx.update(|cx| cx.activate(true));
                    }
                    PlatformEvent::Gallery | PlatformEvent::Settings => {
                        // Same way back as Show, then straight to the screen the
                        // item names, like the Mac status menu.
                        let screen = match event {
                            PlatformEvent::Gallery => window::Screen::Gallery,
                            _ => window::Screen::Settings,
                        };
                        show_main_window();
                        let _ = main_window.update(cx, |view, window, cx| {
                            view.show(screen, window, cx);
                            window.activate_window();
                        });
                        cx.update(|cx| cx.activate(true));
                    }
                    PlatformEvent::OpenOutput => {
                        let output = controller
                            .read_with(cx, |controller, _| controller.paths().capture_root.clone());
                        if let Err(error) = open_path(&output) {
                            tracing::error!(%error, "open output folder");
                        }
                    }
                    PlatformEvent::Exit => {
                        // Same rule as the panel's close button, from the same
                        // predicate: a live capture holds the app open, an error
                        // does not. Guarding on `Idle` instead meant a failed
                        // capture made Exit do nothing at all.
                        let blocked = controller
                            .read_with(cx, |controller, _| controller.state().blocks_exit());
                        if !blocked {
                            cx.update(|cx| cx.quit());
                        }
                    }
                    PlatformEvent::OpenRecent(index) => {
                        let Some(path) = platform::recent_capture(index) else {
                            continue;
                        };
                        let thumb_dir = controller
                            .read_with(cx, |controller, _| controller.paths().thumb_dir.clone());
                        cx.update(|cx| {
                            if let Err(error) = preview::open_preview(cx, &path, &thumb_dir) {
                                tracing::error!(%error, "open recent capture");
                                let _ = open_path(&path);
                            }
                        });
                    }
                }
            }
        })
        .detach();
        if !silent {
            cx.activate(true);
        }
    });
    Ok(())
}

/// Opens the panel, waiting while the GPU cannot make a renderer.
///
/// With the session locked and no monitor attached, Windows refuses the
/// DirectX swap chain (`DXGI_ERROR_NOT_CURRENTLY_AVAILABLE`) until a display
/// comes back. A panic there made a login-started RapidCap exit silently. No
/// window exists yet, so blocking this thread holds up nothing on screen.
fn open_main_window_when_ready(
    cx: &mut App,
    controller: &Entity<AppController>,
    show: bool,
) -> WindowHandle<window::MainWindow> {
    let mut last_log: Option<Instant> = None;
    loop {
        match open_main_window(cx, controller.clone(), show) {
            Ok(handle) => {
                if last_log.is_some() {
                    tracing::info!("main window opened after the renderer became available");
                }
                return handle;
            }
            Err(error) => {
                if last_log.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        "cannot open the main window yet; retrying every 5 s"
                    );
                    last_log = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// Minimise the panel and open the selection overlay. A failure cancels the
/// capture and brings the panel back.
fn open_selection(
    cx: &mut App,
    controller: Entity<AppController>,
    main_window: WindowHandle<window::MainWindow>,
) {
    let _ = main_window.update(cx, |_view, window, _cx| {
        window.minimize_window();
    });
    let opening = open_region_overlay(cx, controller.clone());
    cx.spawn(async move |cx| {
        if let Err(error) = opening.await {
            tracing::error!(%error, "open region overlay");
            let _ = controller.update(cx, |controller, cx| {
                controller.dispatch(CaptureCommand::Cancel, cx)
            });
            let _ = main_window.update(cx, |_view, window, _cx| {
                window.activate_window();
            });
        }
    })
    .detach();
}

/// Put the panel out of the way for the length of a recording.
///
/// Two ways to be out of a recording, and the setting picks which: gone from
/// the screen, or still there and cut out of what the recorder sees. Pair with
/// [`restore_panel`] on the same flag.
fn stow_panel(hide: bool) {
    if hide {
        hide_main_window();
    } else {
        set_panel_recordable(false);
    }
}

/// Undo [`stow_panel`]. A panel that was never hidden is not raised, because
/// raising it is the interruption the setting was turned off to avoid.
fn restore_panel(hidden: bool) {
    if hidden {
        show_main_window();
    } else {
        set_panel_recordable(true);
    }
}

fn prune_logs(directory: &Path, keep: usize) -> std::io::Result<()> {
    let mut logs: Vec<_> = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("rapidcap.log")
        })
        .collect();
    logs.sort_by_key(|entry| entry.file_name());
    let remove_count = logs.len().saturating_sub(keep);
    for entry in logs.into_iter().take(remove_count) {
        fs::remove_file(entry.path())?;
    }
    Ok(())
}

/// Panics append to `crash.log` next to the daily logs, written on the spot.
///
/// The tracing writer is non-blocking, and a panic inside a window procedure
/// aborts the process (it cannot unwind into Win32), so both the message and
/// the last buffered log lines were lost: the app just vanished. The file
/// starts over once it passes 256 KB.
fn install_crash_log(directory: &Path) {
    use std::io::Write as _;
    let path = directory.join("crash.log");
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let fresh = fs::metadata(&path).is_ok_and(|meta| meta.len() > 256 * 1024);
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(!fresh)
            .write(true)
            .truncate(fresh)
            .open(&path)
        {
            let _ = writeln!(
                file,
                "=== unix {unix} v{} thread '{}': {info}\n{backtrace}\n",
                env!("CARGO_PKG_VERSION"),
                thread.name().unwrap_or("?"),
            );
        }
        default(info);
    }));
}

/// What a Copy text or Pin capture produced off the UI thread.
#[cfg(windows)]
enum Extracted {
    Text(extract::Copied),
    Pin(std::path::PathBuf, u32, u32),
}

/// Milliseconds since the OS created this process: the part of startup that
/// runs before the log exists.
#[cfg(windows)]
fn since_process_created_ms() -> Option<u64> {
    use windows::Win32::{
        Foundation::FILETIME,
        System::{
            SystemInformation::GetSystemTimeAsFileTime,
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    // SAFETY: the pseudo-handle is always valid; the out-params are locals.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    // FILETIME counts 100 ns ticks.
    Some(ticks(unsafe { GetSystemTimeAsFileTime() }).saturating_sub(ticks(created)) / 10_000)
}

#[cfg(not(windows))]
fn since_process_created_ms() -> Option<u64> {
    None
}

/// Delete recording `.part` files a crash or hard exit left in `temp_dir`.
/// Only those older than a day: a recording in another session may still
/// be writing its own.
#[cfg(windows)]
fn sweep_parts(temp_dir: &std::path::Path) {
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return;
    };
    let day = Duration::from_secs(24 * 60 * 60);
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .ok()
            .filter(|metadata| metadata.is_file())
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > day);
        if stale && entry.file_name().to_string_lossy().contains(".part") {
            match fs::remove_file(entry.path()) {
                Ok(()) => {
                    tracing::info!(path = %entry.path().display(), "removed orphaned part file")
                }
                Err(error) => {
                    tracing::warn!(%error, path = %entry.path().display(), "remove orphaned part file")
                }
            }
        }
    }
}

/// One throwaway grab and window listing shortly after startup, so the first
/// overlay does not pay for cold GDI and driver paths. Results are dropped;
/// no window is made.
#[cfg(windows)]
fn warm_grab() {
    std::thread::sleep(Duration::from_secs(2));
    let started = Instant::now();
    let grabbed = rapidcap_capture::freeze_screen(&platform::virtual_screen(), false).is_ok();
    let grab_ms = started.elapsed().as_millis() as u64;
    let windows = platform::window_rects::visible_windows().len();
    tracing::info!(
        grabbed,
        grab_ms,
        windows,
        total_ms = started.elapsed().as_millis() as u64,
        "warmed the screen grab"
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_retention_keeps_seven_newest_files() {
        let temp = tempfile::tempdir().unwrap();
        for day in 1..=9 {
            std::fs::write(
                temp.path().join(format!("rapidcap.log.2026-08-{day:02}")),
                b"log",
            )
            .unwrap();
        }
        super::prune_logs(temp.path(), 7).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names.len(), 7);
        assert_eq!(names[0], "rapidcap.log.2026-08-03");
    }
}
