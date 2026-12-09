//! The fast path of [`crate::freeze_screen`]: Desktop Duplication.
//!
//! One `IDXGIOutputDuplication` per output, created by the first grab (the
//! startup warm-up) and cached, with a CPU copy of each output's last
//! acquired frame. Real errors drop the cache; a timeout keeps it. Any
//! failure makes the caller fall back to GDI.
//!
//! Panel-leak rule: duplication hands out the last composed frame, which may
//! predate `hide_for_freeze`. When windows were hidden, a frame is used only
//! if its `LastPresentTime` is later than the QPC instant this grab started -
//! after every hide returned - so DWM composed it without our windows; none
//! within [`FRESH_WAIT`] falls back to GDI. When nothing was hidden, a
//! timeout means the screen has not changed since the last acquired frame,
//! so the cached copy is handed out.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5,
    IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::core::Interface;

use crate::{PhysicalRegion, RawFrame};

/// About one 60 Hz frame plus slack: the hide's composition lands by then.
const FRESH_WAIT: Duration = Duration::from_millis(20);

/// Why a grab fell back; logged once per kind.
pub type Reason = &'static str;

struct Output {
    /// Desktop rect in virtual-screen pixels.
    rect: PhysicalRegion,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    /// The last acquired image, tight BGRA rows, alpha 255.
    last: Vec<u8>,
    has_last: bool,
}

struct Outputs(Vec<Output>);

// SAFETY: D3D11 devices are free-threaded (no SINGLETHREADED flag), and every
// use goes through the `CACHE` mutex, so one thread touches them at a time.
unsafe impl Send for Outputs {}

static CACHE: Mutex<Option<Outputs>> = Mutex::new(None);

/// After a failed `open`, duplication is not tried again before this instant.
/// Opening duplicates every output (tens of ms), so retrying it on each
/// hotkey while it keeps failing made every overlay that much slower.
static RETRY_AT: Mutex<Option<Instant>> = Mutex::new(None);
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// Grab `bounds` through duplication, or say why not.
///
/// `hid_windows`: RapidCap hid windows right before this call, so the grab
/// must come from a frame composed after now.
pub fn grab(bounds: &PhysicalRegion, hid_windows: bool) -> Result<RawFrame, Reason> {
    let after = if hid_windows {
        let mut started = 0i64;
        // SAFETY: writes one i64.
        unsafe { QueryPerformanceCounter(&mut started) }.map_err(|_| "qpc")?;
        Some((started, Instant::now() + FRESH_WAIT))
    } else {
        None
    };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.is_none() {
        let mut retry_at = RETRY_AT.lock().unwrap_or_else(|e| e.into_inner());
        if retry_at.is_some_and(|at| Instant::now() < at) {
            return Err("duplication failed recently");
        }
        match open() {
            Ok(outputs) => {
                *retry_at = None;
                *cache = Some(outputs);
            }
            Err(reason) => {
                *retry_at = Some(Instant::now() + RETRY_AFTER);
                return Err(reason);
            }
        }
    }
    match stitch(cache.as_mut().unwrap(), bounds, after) {
        Ok(frame) => Ok(frame),
        Err(Fail::Keep(reason)) => Err(reason),
        Err(Fail::Drop(reason)) => {
            // Recreate next time: ACCESS_LOST right away (lock screen, UAC,
            // mode change), anything else only after the retry pause, so a
            // duplication that keeps failing does not cost every grab.
            *cache = None;
            if reason != "access lost" {
                *RETRY_AT.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Instant::now() + RETRY_AFTER);
            }
            Err(reason)
        }
    }
}

/// Duplicate every attached output of every adapter.
fn open() -> Result<Outputs, Reason> {
    // SAFETY: plain COM factory calls; results are owned interfaces.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|_| "no dxgi factory")?;
        let mut outputs = Vec::new();
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut device = None;
            let mut context = None;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let desc = output.GetDesc().map_err(|_| "output desc")?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                if device.is_none() {
                    create_device(&adapter, &mut device, &mut context)?;
                }
                let (Some(device), Some(context)) = (&device, &context) else {
                    return Err("no d3d11 device");
                };
                // `DuplicateOutput1` asking for BGRA8 makes Windows convert
                // an HDR (FP16) desktop to SDR for us; plain `DuplicateOutput`
                // would hand out FP16 frames, so HDR fell back to GDI.
                let dup = match output.cast::<IDXGIOutput5>() {
                    Ok(output5) => {
                        output5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])
                    }
                    Err(_) => output
                        .cast::<IDXGIOutput1>()
                        .map_err(|_| "no IDXGIOutput1")?
                        .DuplicateOutput(device),
                }
                .map_err(|e| {
                    if e.code() == DXGI_ERROR_UNSUPPORTED {
                        "output does not support duplication"
                    } else {
                        "DuplicateOutput failed"
                    }
                })?;
                let mode = dup.GetDesc();
                if mode.Rotation != DXGI_MODE_ROTATION_IDENTITY
                    && mode.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
                {
                    return Err("rotated output");
                }
                let r = desc.DesktopCoordinates;
                outputs.push(Output {
                    rect: PhysicalRegion {
                        x: r.left,
                        y: r.top,
                        width: (r.right - r.left) as u32,
                        height: (r.bottom - r.top) as u32,
                    },
                    device: device.clone(),
                    context: context.clone(),
                    dup,
                    staging: None,
                    last: Vec::new(),
                    has_last: false,
                });
            }
        }
        if outputs.is_empty() {
            return Err("no duplicable output");
        }
        Ok(Outputs(outputs))
    }
}

unsafe fn create_device(
    adapter: &IDXGIAdapter1,
    device: &mut Option<ID3D11Device>,
    context: &mut Option<ID3D11DeviceContext>,
) -> Result<(), Reason> {
    // SAFETY: out-params are live locals owned by the caller.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(device),
            None,
            Some(context),
        )
    }
    .map_err(|_| "D3D11CreateDevice failed")
}

/// A grab that could not use duplication.
enum Fail {
    /// Nothing is wrong with the duplication; keep it for the next grab.
    Keep(Reason),
    /// The duplication is unusable; recreate it next time.
    Drop(Reason),
}

fn stitch(
    outputs: &mut Outputs,
    bounds: &PhysicalRegion,
    after: Option<(i64, Instant)>,
) -> Result<RawFrame, Fail> {
    let stride = bounds.width as usize * 4;
    // Gaps between monitors stay black and opaque, as GDI leaves them.
    let mut bytes = [0, 0, 0, 255].repeat(bounds.width as usize * bounds.height as usize);
    for output in &mut outputs.0 {
        let Some(span) = overlap(bounds, &output.rect) else {
            continue;
        };
        refresh(output, after)?;
        let width = output.rect.width as usize * 4;
        let row = span.width * 4;
        for y in 0..span.height {
            let from = (span.src_y + y) * width + span.src_x * 4;
            let to = (span.dst_y + y) * stride + span.dst_x * 4;
            bytes[to..to + row].copy_from_slice(&output.last[from..from + row]);
        }
    }
    Ok(RawFrame {
        bytes,
        width: bounds.width,
        height: bounds.height,
        stride: stride as u32,
    })
}

/// Bring `output.last` up to the current screen.
///
/// `after` is `Some((qpc, deadline))` when windows were hidden for this grab:
/// then only a frame presented after `qpc` counts, waited for until
/// `deadline`. With `None` a timeout means nothing changed since the last
/// acquired frame, so `output.last` already is the screen.
///
/// Duplication keeps only the newest image, so one acquired frame is the
/// screen: return on it. The old "drain until empty" loop never ended on a
/// high refresh monitor (359 Hz queues a frame per acquire) and held the UI
/// thread with the panel hidden. Every path also ends by one deadline.
fn refresh(output: &mut Output, after: Option<(i64, Instant)>) -> Result<(), Fail> {
    let deadline = after.map_or_else(|| Instant::now() + FRESH_WAIT, |(_, deadline)| deadline);
    let hid_windows = after.is_some();
    loop {
        let wait = if !hid_windows && output.has_last {
            Duration::ZERO
        } else {
            deadline.saturating_duration_since(Instant::now())
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: out-params are live locals.
        match unsafe {
            output
                .dup
                .AcquireNextFrame(wait.as_millis() as u32, &mut info, &mut resource)
        } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                return no_new_frame(hid_windows, output.has_last);
            }
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Err(Fail::Drop("access lost")),
            Err(_) => return Err(Fail::Drop("AcquireNextFrame failed")),
        }
        // Pointer-only updates carry LastPresentTime 0: not a new image.
        let copied = match resource {
            Some(resource) if info.LastPresentTime != 0 => copy_frame(output, &resource),
            _ => Ok(()),
        };
        // SAFETY: a frame is held - AcquireNextFrame succeeded.
        let _ = unsafe { output.dup.ReleaseFrame() };
        copied?;
        if info.LastPresentTime != 0 {
            output.has_last = true;
            if after.is_none_or(|(qpc, _)| info.LastPresentTime > qpc) {
                return Ok(());
            }
        }
        // Only pointer moves or frames older than the hide so far.
        if Instant::now() >= deadline {
            return no_new_frame(hid_windows, output.has_last);
        }
    }
}

/// No usable new frame arrived: hand out the cached copy, or fall back.
/// With windows hidden the cache may still show them, so it never counts.
fn no_new_frame(hid_windows: bool, has_last: bool) -> Result<(), Fail> {
    if hid_windows {
        Err(Fail::Keep("no frame newer than the hide"))
    } else if has_last {
        Ok(())
    } else {
        Err(Fail::Keep("no frame yet"))
    }
}

/// Copy the acquired frame into `output.last`, BGRA with opaque alpha.
fn copy_frame(output: &mut Output, resource: &IDXGIResource) -> Result<(), Fail> {
    // SAFETY: COM calls on live interfaces; the mapped rows are read only
    // inside Map/Unmap, within RowPitch * Height.
    unsafe {
        let texture: ID3D11Texture2D = resource
            .cast()
            .map_err(|_| Fail::Drop("frame is not a texture"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if desc.Width != output.rect.width || desc.Height != output.rect.height {
            return Err(Fail::Drop("frame size differs from the output"));
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Fail::Drop("non-BGRA8 frame (HDR?)"));
        }
        if output.staging.is_none() {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                MipLevels: 1,
                ArraySize: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut staging = None;
            output
                .device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|_| Fail::Drop("staging texture failed"))?;
            output.staging = staging;
        }
        let staging = output
            .staging
            .as_ref()
            .ok_or(Fail::Drop("staging texture failed"))?;
        output.context.CopyResource(staging, &texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        output
            .context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|_| Fail::Drop("Map failed"))?;
        let pitch = mapped.RowPitch as usize;
        let source =
            std::slice::from_raw_parts(mapped.pData as *const u8, pitch * desc.Height as usize);
        let row = desc.Width as usize * 4;
        output.last.resize(row * desc.Height as usize, 0);
        for (y, out) in output.last.chunks_exact_mut(row).enumerate() {
            for (out, pixel) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(source[y * pitch..y * pitch + row].as_chunks::<4>().0)
            {
                *out = [pixel[0], pixel[1], pixel[2], 255];
            }
        }
        output.context.Unmap(staging, 0);
        Ok(())
    }
}

/// Where one output's pixels land in the grab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    src_x: usize,
    src_y: usize,
    dst_x: usize,
    dst_y: usize,
    width: usize,
    height: usize,
}

/// The part of `output` inside `bounds`, both in virtual-screen pixels.
fn overlap(bounds: &PhysicalRegion, output: &PhysicalRegion) -> Option<Span> {
    let left = bounds.x.max(output.x);
    let top = bounds.y.max(output.y);
    let right = (bounds.x + bounds.width as i32).min(output.x + output.width as i32);
    let bottom = (bounds.y + bounds.height as i32).min(output.y + output.height as i32);
    (right > left && bottom > top).then(|| Span {
        src_x: (left - output.x) as usize,
        src_y: (top - output.y) as usize,
        dst_x: (left - bounds.x) as usize,
        dst_y: (top - bounds.y) as usize,
        width: (right - left) as usize,
        height: (bottom - top) as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(x: i32, y: i32, width: u32, height: u32) -> PhysicalRegion {
        PhysicalRegion {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn cached_frame_is_used_only_when_it_cannot_show_hidden_windows() {
        // Nothing hidden: the cached frame is the screen.
        assert!(no_new_frame(false, true).is_ok());
        assert!(no_new_frame(false, false).is_err());
        // Windows hidden: the cache may show them, so fall back.
        assert!(no_new_frame(true, true).is_err());
    }

    #[test]
    fn second_monitor_left_of_primary_lands_at_the_origin() {
        let bounds = region(-1920, 0, 4480, 1440);
        let left = overlap(&bounds, &region(-1920, 360, 1920, 1080)).unwrap();
        assert_eq!(
            left,
            Span {
                src_x: 0,
                src_y: 0,
                dst_x: 0,
                dst_y: 360,
                width: 1920,
                height: 1080
            }
        );
        let primary = overlap(&bounds, &region(0, 0, 2560, 1440)).unwrap();
        assert_eq!(
            primary,
            Span {
                src_x: 0,
                src_y: 0,
                dst_x: 1920,
                dst_y: 0,
                width: 2560,
                height: 1440
            }
        );
    }

    #[test]
    fn a_monitor_region_cuts_only_its_output() {
        let bounds = region(100, 50, 200, 100);
        let span = overlap(&bounds, &region(0, 0, 2560, 1440)).unwrap();
        assert_eq!(
            span,
            Span {
                src_x: 100,
                src_y: 50,
                dst_x: 0,
                dst_y: 0,
                width: 200,
                height: 100
            }
        );
        assert_eq!(overlap(&bounds, &region(2560, 0, 1920, 1080)), None);
        // Touching edges share no pixel.
        assert_eq!(overlap(&region(0, 0, 10, 10), &region(10, 0, 10, 10)), None);
    }
}
