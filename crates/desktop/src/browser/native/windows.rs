use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::mpsc,
};

use anyhow::{Context as _, Result, ensure};
use gpui::Window;
use tempfile::TempDir;
use webview2_com::{
    BrowserProcessExitedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2EnvironmentCompletedHandler, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::*, wait_with_pump,
};
use windows::{
    Win32::Foundation::{E_POINTER, E_UNEXPECTED},
    core::{BOOL, Error, HSTRING, Interface, PCWSTR},
};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

pub(super) fn create(window: &Window, builder: WebViewBuilder<'_>) -> Result<WebView> {
    let data = tempfile::Builder::new()
        .prefix("astynomux-preview-")
        .tempdir()?;
    let environment = environment(&data).context("Cannot start the installed WebView2 Runtime")?;
    cleanup_after_exit(&environment, data)?;
    let view = builder
        .with_environment(environment)
        .with_general_autofill_enabled(false)
        .with_browser_accelerator_keys(false)
        .with_default_context_menus(false)
        .build_as_child(window)
        .context("Cannot attach WebView2 to this window")?;
    // No URL has been submitted yet. Fail closed on obsolete runtimes rather than
    // silently falling back to an ordinary profile or launching OS scheme handlers.
    let core = view.webview();
    unsafe {
        let profile = core.cast::<ICoreWebView2_13>()?.Profile()?;
        let mut private = BOOL::default();
        profile.IsInPrivateModeEnabled(&mut private)?;
        ensure!(
            private.as_bool(),
            "WebView2 did not create an InPrivate profile"
        );
        profile
            .cast::<ICoreWebView2Profile3>()?
            .SetPreferredTrackingPreventionLevel(COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT)?;
        let settings = core.Settings()?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings
            .cast::<ICoreWebView2Settings4>()?
            .SetIsPasswordAutosaveEnabled(false)?;
        settings
            .cast::<ICoreWebView2Settings8>()?
            .SetIsReputationCheckingRequired(false)?;
        view.controller()
            .cast::<ICoreWebView2Controller4>()?
            .SetAllowExternalDrop(false)?;
        core.cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                    args.ok_or_else(|| Error::from(E_POINTER))?.SetCancel(true)
                })),
                &mut 0,
            )?;
    }
    Ok(view)
}

fn environment(data: &TempDir) -> Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    let options = CoreWebView2EnvironmentOptions::default();
    // GPUI's window thread is already an OLE STA. The options are exclusively
    // ours until passed to the runtime. No installer or fixed engine path.
    unsafe {
        options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE);
        options.set_is_custom_crash_reporting_enabled(true); // No Microsoft crash uploads.
        options.set_additional_browser_arguments(concat!(
            "--disable-background-networking --disable-component-update --disable-sync ",
            "--no-first-run --no-pings --metrics-recording-only ",
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,MediaRouter"
        ).into());
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(data.path().as_os_str()),
            &ICoreWebView2EnvironmentOptions::from(options),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
                let result = result.and_then(|_| env.ok_or_else(|| Error::from(E_POINTER)));
                tx.send(result).map_err(|_| Error::from(E_UNEXPECTED))
            })),
        )?;
    }
    Ok(wait_with_pump(rx)??)
}

// WebView2 still holds files after the controller closes. Its BrowserProcessExited
// event, not the view's Drop, is the supported point for deleting the data folder.
fn cleanup_after_exit(env: &ICoreWebView2Environment, dir: TempDir) -> Result<()> {
    let env = env.cast::<ICoreWebView2Environment5>()?;
    let dir = RefCell::new(Some(dir));
    let token = Rc::new(Cell::new(0));
    let registered = token.clone();
    let keep_alive = env.clone();
    let mut registration = 0;
    unsafe {
        env.add_BrowserProcessExited(
            &BrowserProcessExitedEventHandler::create(Box::new(move |_, _| {
                drop(dir.take());
                keep_alive.remove_BrowserProcessExited(registered.get())
            })),
            &mut registration,
        )?;
    }
    token.set(registration);
    Ok(())
}
