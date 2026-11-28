//! Design tokens.
//!
//! Every colour, size and radius the UI uses lives here. Nothing outside this
//! module writes a literal `rgb()` / `px()` for a themed value.
//!
//! Every element carries the same [`BORDER`]-pixel [`border_card`] on all four
//! sides. There used to be a 1px top-only highlight instead, which read as an
//! element with a border along one edge and nothing along the other three.
//!
//! Dark only. The panel floats over arbitrary desktop content, the overlay and
//! HUD are dark by necessity, and the recessed shadow does not invert.

// The palette is defined as a whole; surfaces adopt it phase by phase. Warning
// on a token the overlay has not reached yet would only invite deleting it and
// re-adding it later.
#![allow(dead_code)]

use gpui::{
    BoxShadow, FontFeatures, Hsla, Pixels, Styled, WindowBackgroundAppearance, point, px, relative,
    rgb, rgba,
};

// ---------------------------------------------------------------- glass
//
// GPUI cannot refract or blur per element, so the Mac's Liquid Glass becomes
// a blurred window backdrop plus translucent white fills and a 1px white rim.

/// Main windows (panel, settings, gallery). Opaque, not Mica: GPUI drops
/// ClearType for any non-opaque window (`gpui/src/window.rs`
/// `should_use_subpixel_rendering`) and grayscale text looks blurry.
/// [`bg_body_glass`] is therefore fully opaque.
pub fn window_background() -> WindowBackgroundAppearance {
    WindowBackgroundAppearance::Opaque
}
/// Body fill. Opaque: an opaque window clears to white, so the old 80%
/// `#1e1e1e` blended to a washed-out `#4b4b4b`. The Mac's `#2c2c2e` read as flat
/// grey on Windows displays, so the body is a near-black with a cool tint;
/// [`glass`] cards on it land at `#222428`.
pub fn bg_body_glass() -> Hsla {
    rgb(0x14161b).into()
}
/// A glass element at rest: card, chip, segment track, section card, tile,
/// icon button. White 6% over the cool body: #222428.
pub fn glass() -> Hsla {
    rgba(0xffffff0f).into()
}
/// A glass element under the pointer. White 13%: 7% stronger than rest.
pub fn glass_hover() -> Hsla {
    rgba(0xffffff21).into()
}
/// A glass element under a held mouse button. White 4%: it sinks below rest,
/// so a press reads apart from a hover.
pub fn glass_pressed() -> Hsla {
    rgba(0xffffff0a).into()
}
/// The glass rim, drawn [`BORDER`] wide. White 8%.
pub fn glass_edge() -> Hsla {
    rgba(0xffffff14).into()
}
/// Accent over glass at the Mac's tint: 0.28 card, 0.22 chip, 0.30 preset.
pub fn glass_tint(pct: f32) -> Hsla {
    accent().opacity(pct)
}
/// HUD and overlay pills, over a transparent window.
pub fn hud_glass() -> Hsla {
    rgba(0x1c1c1cb3).into()
}
/// `.secondary`: cool grey, 7:1 on the body.
pub fn text_secondary() -> Hsla {
    rgb(0x9aa0aa).into()
}
/// `.tertiary`: dim cool grey.
pub fn text_tertiary() -> Hsla {
    rgb(0x6c717b).into()
}

// ---------------------------------------------------------------- surfaces

/// Panel body, below the titlebar.
pub fn bg_body() -> Hsla {
    rgb(0x14161b).into()
}

/// Titlebar strip. Deliberately *lighter* than the body — the tone step is the
/// separator, there is no border.
pub fn bg_titlebar() -> Hsla {
    rgb(0x1a1c22).into()
}

/// Cards, chips, menus, the status well.
pub fn bg_card() -> Hsla {
    rgb(0x1f2228).into()
}

/// Hover fill for cards, chips and rows.
pub fn bg_hover() -> Hsla {
    rgb(0x2a2d35).into()
}

/// Hover fill for titlebar buttons, which sit on the lighter strip.
pub fn bg_titlebar_hover() -> Hsla {
    rgb(0x262930).into()
}

/// Segmented control track, header badge.
pub fn bg_track() -> Hsla {
    rgb(0x262930).into()
}

/// Read-only fields: the path and the hotkey. Darker than the body it sits in,
/// which is what makes a well look cut rather than raised - a fill lighter than
/// its surround is a button no matter what shadow you put on it.
pub fn bg_well() -> Hsla {
    rgb(0x0f1014).into()
}

// ---------------------------------------------------------------- borders

/// Outer border on every element. [`BORDER`] pixels, all four sides.
///
/// Was `0x202020`, which is 1.1:1 on [`bg_card`] - a border nobody could see.
/// This reads on both the card and the body fill without becoming a grid.
pub fn border_card() -> Hsla {
    rgb(0x2e3139).into()
}

// ---------------------------------------------------------------- text

/// `.primary`: near-white, faintly cool. Wordmark, titles, hovered icons.
pub fn text_primary() -> Hsla {
    rgb(0xf2f3f5).into()
}

/// Card and row labels.
pub fn text_label() -> Hsla {
    rgb(0xdcdee3).into()
}

/// Header badge.
pub fn text_badge() -> Hsla {
    rgb(0xe2e4e8).into()
}

/// Pill text. 4.6:1 on [`bg_pill_off`] — `0x7a7a7a` measured 2.4:1 and failed AA.
pub fn text_pill() -> Hsla {
    rgb(0xa9adb5).into()
}

/// Titlebar icons and titles at rest. 3.6:1 on the titlebar strip.
pub fn text_muted() -> Hsla {
    rgb(0x8b909a).into()
}

/// A toggle chip's label while the toggle is off. Between [`text_label`] and
/// [`text_muted`]: still readable, but visibly not the on state.
pub fn text_off() -> Hsla {
    rgb(0xa9adb5).into()
}

/// Row icons at rest. Never used for text.
pub fn text_dim() -> Hsla {
    rgb(0x7a7f89).into()
}

// ---------------------------------------------------------------- state

/// Off-state pill background.
pub fn bg_pill_off() -> Hsla {
    rgb(0x33363f).into()
}

/// Selection, focus, active segment.
pub fn accent() -> Hsla {
    rgb(0x3478f6).into()
}

/// Accent at 16% — selected card fill.
pub fn accent_fill() -> Hsla {
    rgba(0x3478f629).into()
}

/// Accent at 20% — enabled pill fill.
pub fn accent_pill() -> Hsla {
    rgba(0x3478f633).into()
}

/// Accent text on an accent fill.
pub fn accent_text() -> Hsla {
    rgb(0x8fb6fb).into()
}

/// Accent at 45% — the border of a chip whose fill is [`accent_fill`].
///
/// Full [`accent`] around a 16% fill reads as a focus ring rather than as a
/// selected chip, and the two have to stay tellable apart: a gallery filter can
/// be on and focused at the same time.
pub fn accent_edge() -> Hsla {
    rgba(0x3478f673).into()
}

/// A capture is running. The recording dot — nothing else.
pub fn rec() -> Hsla {
    rgb(0xff2d2d).into()
}

/// Recording pill fill.
pub fn rec_pill() -> Hsla {
    rgba(0xff2d2d2e).into()
}

/// Recording pill text.
pub fn rec_text() -> Hsla {
    rgb(0xff8a8a).into()
}

/// Destructive buttons: Stop, Cancel, Close hover.
pub fn danger() -> Hsla {
    rgb(0xc92a2a).into()
}

/// Hovered destructive button.
pub fn danger_hover() -> Hsla {
    rgb(0xd93b3b).into()
}

/// Failure. Amber rather than red, so an error never reads as a live capture.
pub fn warn() -> Hsla {
    rgb(0xe8a33d).into()
}

/// Error bar background.
pub fn warn_fill() -> Hsla {
    rgba(0xe8a33d1f).into()
}

/// Retry and Copy log, on the error bar. Filled rather than outlined: the bar
/// is already inside an amber border, and a second border reads as a box in a
/// box.
pub fn warn_ghost() -> Hsla {
    rgba(0xe8a33d29).into()
}

/// Hovered [`warn_ghost`].
pub fn warn_ghost_hover() -> Hsla {
    rgba(0xe8a33d42).into()
}

/// The ring around a hotkey field whose chord another app owns. The design
/// draws it at 55% rather than at [`warn`]'s full strength: the field is a
/// recessed well, and a solid amber outline on it reads as an error to fix
/// rather than a note about another app.
pub fn warn_ring() -> Hsla {
    rgba(0xe8a33d8c).into()
}

/// Error message text. 8.1:1 on [`warn_fill`].
pub fn warn_text() -> Hsla {
    rgb(0xf0c07a).into()
}

// ---------------------------------------------------------------- gallery

/// A gallery tile's thumbnail, top-left to bottom-right, before the thumbnail
/// itself arrives.
///
/// A tone rather than a spinner: a grid of nine spinners is nine things moving
/// for the half second the folder takes to decode, and the tile is 118px wide -
/// there is no room for a spinner that is not also the whole picture.
pub fn thumb_from() -> Hsla {
    rgb(0x2a2d35).into()
}

/// See [`thumb_from`].
pub fn thumb_to() -> Hsla {
    rgb(0x1a1c22).into()
}

/// The kind and duration badges, which sit over a thumbnail of any brightness.
/// Nearly opaque for that reason - a 50% scrim is legible over a screenshot of
/// an editor and illegible over a screenshot of a document.
pub fn thumb_badge() -> Hsla {
    rgba(0x111111d1).into()
}

/// Darkens the thumbnail under a tile's hover actions.
pub fn thumb_scrim() -> Hsla {
    rgba(0x0a0a0a9e).into()
}

/// A hover action button on a tile.
pub fn thumb_action() -> Hsla {
    rgba(0x1f2228eb).into()
}

/// See [`thumb_action`].
pub fn thumb_action_hover() -> Hsla {
    rgb(0x2e3139).into()
}

// ---------------------------------------------------------------- overlay

/// Full-screen dim while selecting.
pub fn overlay_scrim() -> Hsla {
    rgba(0x0000008c).into()
}

/// Inside the drag rect.
pub fn overlay_drag_fill() -> Hsla {
    rgba(0x0000002e).into()
}

/// Tint over a hovered window.
pub fn overlay_window_fill() -> Hsla {
    rgba(0x3478f624).into()
}

/// Floating size badge and hint pill. The card tone at 92%.
pub fn overlay_float() -> Hsla {
    rgba(0x1c1c1ceb).into()
}

/// HUD background.
///
/// Nearly opaque on Windows, where the pill sits directly on whatever is being
/// recorded and a translucent fill leaves the bar unreadable over a bright
/// desktop. macOS puts frosted glass behind it - see `blur_behind` - so the
/// tint there is thin enough for the blur to come through; a 97% fill over
/// frosted glass is just a 97% fill.
pub fn hud_bg() -> Hsla {
    if cfg!(target_os = "macos") {
        rgba(0x1c1c1cb3).into()
    } else {
        rgba(0x1c1c1cf7).into()
    }
}

// ---------------------------------------------------------------- metrics

// Spacing scale, logical px. Every inset and gap in window chrome uses one:
//   SPACE_4   hairline air: icon to label inside one control
//   SPACE_8   between rows of one group (toolbar rows, canvas gap)
//   SPACE_12  window insets: below the titlebar, sides, bottom
//   SPACE_16  between sections
// Section label to its card is 6 (GAP_CHIP), the one off-scale value.
pub const SPACE_4: f32 = 4.0;
pub const SPACE_8: f32 = 8.0;
pub const SPACE_12: f32 = 12.0;
pub const SPACE_16: f32 = 16.0;

/// The one spacing value. Grid gaps, row gaps, group gaps — no exceptions.
/// Superseded by the named gaps below, which are the Mac's own numbers;
/// left until every caller has moved.
pub const GAP: f32 = 9.0;
/// Panel body padding, all four sides of every window body.
pub const PAD: f32 = 12.0;
/// Cards, section cards, tiles.
pub const RADIUS: f32 = 12.0;
/// Preset cards and the larger settings surfaces.
pub const RADIUS_LG: f32 = 14.0;
/// Window corner (DWM draws 8 on Windows 11 and cannot be changed).
pub const RADIUS_FRAME: f32 = 8.0;
/// Pills, chips, tracks.
pub const RADIUS_PILL: f32 = 999.0;

/// Relative line height. GPUI defaults to 1.618 x size; SwiftUI draws SF at
/// about 1.2, so without this every one-line text box is 40% too tall and
/// sits off-centre in its fixed-height row.
pub const LINE: f32 = 1.2;
/// The UI face. Windows: Segoe UI Variable Text, the Windows 11 UI face. It
/// is hinted for ClearType, so stems snap to whole pixels at every size;
/// unhinted Inter drew colour fringes and uneven stems at 150%. Windows 10
/// lacks it, so [`pick_ui_font`] swaps in [`UI_FONT_FALLBACK`]. macOS keeps
/// bundled Inter (OFL, `assets/fonts`), which the Mac reference was tuned against.
pub const UI_FONT: &str = if cfg!(target_os = "macos") {
    "Inter"
} else {
    "Segoe UI Variable Text"
};
/// Windows 10 has Segoe UI but not the Variable family.
pub const UI_FONT_FALLBACK: &str = "Segoe UI";

static UI_FAMILY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// Chooses the UI family once, before the first window. GPUI reads
/// `font_fallbacks` only after the primary family resolves, so a missing
/// primary falls to its generic list and SEMIBOLD drew at regular weight.
pub fn pick_ui_font(cx: &gpui::App) {
    let installed = cfg!(target_os = "macos")
        || cx
            .text_system()
            .all_font_names()
            .iter()
            .any(|name| name == UI_FONT);
    let _ = UI_FAMILY.set(if installed { UI_FONT } else { UI_FONT_FALLBACK });
}

/// Gaps, by place, as the Mac stacks use them.
pub const GAP_PANEL: f32 = 8.0;
pub const GAP_CHIP: f32 = 6.0;
pub const GAP_GRID: f32 = 10.0;
pub const GAP_SECTION: f32 = 14.0;

/// Title row. 40 tall so the 22px round buttons sit 9 below the window edge,
/// about the body's bottom inset; at 28 they nearly touched the top.
pub const TITLE_H: f32 = 40.0;
pub const TITLE_PAD_L: f32 = 12.0;
pub const TITLE_PAD_R: f32 = 10.0;
pub const TITLE_GAP: f32 = 6.0;

pub const SETTINGS_W: f32 = 440.0;
pub const GALLERY_W: f32 = 540.0;

pub const CARD_PAD: f32 = 10.0;
pub const CARD_ICON: f32 = 15.0;
pub const CARD_ICON_BOX: f32 = 20.0;
pub const CHIP_PX: f32 = 10.0;
pub const STATUS_DOT: f32 = 6.0;
pub const SEG_H: f32 = 22.0;
pub const SEG_PX: f32 = 10.0;
pub const FPS_CHIP_H: f32 = 20.0;
/// Round glass icon button (title row, preview toolbar) and its glyph.
pub const ICON_BTN: f32 = 22.0;
pub const ICON_BTN_GLYPH: f32 = 11.0;
pub const ROW_MIN_H: f32 = 34.0;
pub const ROW_GAP: f32 = 12.0;
pub const HUD_BTN: f32 = 24.0;

/// Fixed panel width, the Mac's 372. Long names truncate; this never moves.
pub const PANEL_W: f32 = 372.0;
/// Panel height: the Mac's 256, plus 12 for the taller title row, plus the
/// 12 inset below it that every window shares. Fixed, like the width: the
/// error bar replaces the footer row rather than adding one, so no state is
/// taller than any other.
pub const PANEL_H: f32 = 280.0;
/// Settings window, as on the Mac. Still fixed and still shorter than the
/// content - the column scrolls, it just does not have to scroll much.
pub const SETTINGS_H: f32 = 540.0;
/// Gallery window height. The Mac's is 460; this stays 465 until the gallery
/// grid moves to the Mac layout, because `gallery` asserts its tile arithmetic
/// against this number.
pub const GALLERY_H: f32 = 460.0;

/// The titlebar, and the panel it sits on.
///
/// Every number in this group is a *design* pixel and reaches the screen through
/// [`u`], because the bar is the one part of the window that has to keep step
/// with the native titlebars around it — see [`u`] for why.
///
/// The heights are cumcord's, measured off its source rather than its pixels:
/// `TITLEBAR_HEIGHT` 30, window buttons 34 wide by the full bar height, 13px
/// glyphs, a 9px leading inset and 8px between everything. Matching it by eye
/// is what produced the 22px bar this replaces.
/// Raised from 30 to 40 so Back and the folder button sit 8 below the edge
/// rather than 3, matching the panel's title row.
pub const TITLEBAR_H: f32 = 40.0;
/// Minimize and close on Windows. Wider than they are tall, which is what a
/// titlebar control is; full bar height so the screen corner stays clickable.
pub const WIN_BTN_W: f32 = 34.0;
/// Back and Open output folder, on both platforms: a square inset in the bar
/// rather than a full-height slab, so the hover has air around it.
pub const BAR_BTN: f32 = 24.0;
pub const BAR_BTN_RADIUS: f32 = 6.0;
/// Mark, wordmark and window-control glyphs. One size, the whole bar.
pub const TITLEBAR_GLYPH: f32 = 13.0;
/// Leading inset before the mark.
///
/// Windows leaves this corner empty and puts its controls on the trailing edge,
/// so 9px is the whole inset. macOS owns it: the close, minimise and zoom
/// buttons are real AppKit views placed at [`TRAFFIC_LIGHT_X`] and span 54px
/// from there, so the mark starts clear of them instead.
pub fn titlebar_leading() -> f32 {
    if cfg!(target_os = "macos") { 72.0 } else { 9.0 }
}
/// Leading inset of the macOS traffic lights inside the bar.
///
/// The vertical inset is not a free constant: GPUI resizes AppKit's titlebar
/// container to the button height plus twice it, which centres the button's
/// 14pt frame in the bar at `(TITLEBAR_H - 14) / 2`. Centred frames were
/// measured a point low against the mark and title on macOS 27 - AppKit draws
/// the 12pt circle off-centre inside its frame - so the inset is one point
/// shorter than the arithmetic says.
#[cfg(target_os = "macos")]
pub const TRAFFIC_LIGHT_X: f32 = 10.0;
/// See [`TRAFFIC_LIGHT_X`].
#[cfg(target_os = "macos")]
pub const TRAFFIC_LIGHT_Y: f32 = (TITLEBAR_H - 14.0) / 2.0 - 1.0;
/// Between the mark and the wordmark, and between the two window controls.
pub const TITLEBAR_GAP: f32 = 8.0;

/// A design measurement, in the unit the interface is drawn in.
///
/// Every number in this module is a *design* pixel and reaches the screen
/// through here. Windows applies Settings > Accessibility > Text size to its own
/// chrome and to nothing an app draws for itself, so an interface authored in
/// raw pixels stays put while every native window on the machine grows - at 130%
/// this panel was drawing a titlebar close to half the height of the one on the
/// window beside it. One multiply here scales the whole panel with the system
/// instead.
///
/// This is *not* the display's DPI scale. GPUI already applies that underneath,
/// which is why the unit stays logical pixels rather than physical ones.
pub fn u(value: f32) -> Pixels {
    px(value * crate::platform::text_scale())
}

/// [`u`], for the callers that need the number rather than the type: window
/// bounds and the Win32 placement behind them.
pub fn scaled(value: f32) -> f32 {
    value * crate::platform::text_scale()
}

pub const CARD_H: f32 = 70.0;
/// What a card that did not arm the open overlay drops to.
///
/// The panel sits behind a translucent scrim while the user is dragging a
/// region, so it is still legible. Dimming everything but the armed card is
/// what makes it read as waiting on that card rather than as frozen.
pub const CARD_DIMMED: f32 = 0.45;
pub const CHIP_H: f32 = 26.0;
pub const CHIP_MAX_W: f32 = 152.0;
pub const STATUS_H: f32 = 26.0;
pub const SEGMENT: f32 = 32.0;
pub const MARK: f32 = 34.0;
/// The mark's glyph inside the logo tile.
pub const MARK_GLYPH: f32 = 24.0;
/// Shortcut badge on a mode card.
pub const BADGE_H: f32 = 17.0;
/// Segmented control: 2px track padding around 22px slots.
pub const SEG_PAD: f32 = 2.0;
/// Gap between the header row and the grid, on top of the 9px column gap.
pub const HEADER_MB: f32 = 3.0;

/// The smallest target in the body of the panel that is not a segment slot.
/// The titlebar's window controls sit under it at 34 x 30 - what a titlebar
/// control is - because the screen corner makes close clickable regardless.
pub const TARGET_MIN: f32 = 36.0;

/// Recording HUD pill.
pub const HUD_H: f32 = 34.0;
/// Fixed, because the status text changes length on every state change and a
/// pill that sizes to its content drags the buttons sideways underneath the
/// pointer. The status column absorbs the difference instead.
pub const HUD_W: f32 = 164.0;
/// The HUD dims to this once the pointer has been away for a few seconds.
pub const HUD_IDLE_OPACITY: f32 = 0.55;
/// Overlay size badge and hint pill. One height, so they share a baseline.
pub const FLOAT_H: f32 = 30.0;
/// Corner grip on the drag rect.
pub const HANDLE: f32 = 7.0;
/// Recording frame thickness, in physical pixels.
pub const FRAME: u32 = 3;
/// Element border, in logical pixels: the 1px glass rim, in [`glass_edge`].
pub const BORDER: f32 = 1.0;

// ---------------------------------------------------------------- depth

/// A pill's radius is clamped to half its height, whatever `RADIUS_PILL` says.
pub fn pill_radius(height: f32) -> f32 {
    height / 2.0
}

/// Recessed: the element is read-only. Cut into the panel rather than sitting
/// on it. Never combined with a border.
pub fn recessed() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x0000008c).into(),
        offset: point(u(0.0), u(1.0)),
        blur_radius: u(3.0),
        spread_radius: u(0.0),
        inset: true,
    }]
}

/// The focus ring, for a control that cannot show one in its border.
///
/// Most controls turn their own border accent, which is the cheapest ring
/// there is and reads correctly on anything with a background darker than the
/// accent. It fails on exactly the controls the design calls filled: an armed
/// mode card already has an accent border, a switch that is on is an accent
/// fill, and a 2px accent line inside either of those is not a ring, it is
/// nothing. `spacer` is what sits behind the control - the ring is drawn 2px
/// clear of it in that colour, so accent never touches accent or red.
///
/// `gap` is 2 everywhere except the switch, which the design gives 3: it is
/// the one control with no border, and a ring 2px off a bare pill reads as
/// part of the pill.
///
/// Two shadows rather than an outline because GPUI has none, which is also
/// how the design draws it: `0 0 0 2px #0A0A0A, 0 0 0 4px accent`.
///
/// In the opposite order, though. CSS paints the first shadow of a list on
/// top; GPUI paints them in the order they are given, so the accent goes down
/// first and the spacer is painted over it to cut the gap back out.
pub fn focus_ring(spacer: Hsla, gap: f32) -> Vec<BoxShadow> {
    let ring = |color: Hsla, spread: f32| BoxShadow {
        color,
        // Hard-edged, which the shader has a branch for: at blur 0 it fills
        // the rounded rect outright instead of integrating a gaussian.
        offset: point(u(0.0), u(0.0)),
        blur_radius: u(0.0),
        spread_radius: u(spread),
        inset: false,
    };
    vec![ring(accent(), gap + FOCUS_RING), ring(spacer, gap)]
}

/// How wide the ring itself is drawn.
const FOCUS_RING: f32 = 2.0;

/// Floating surfaces: menus, the HUD.
pub fn floating() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x00000099).into(),
        offset: point(u(0.0), u(10.0)),
        blur_radius: u(28.0),
        spread_radius: u(0.0),
        inset: false,
    }]
}

// ---------------------------------------------------------------- type

/// Five text roles, whole-number sizes only. Fractional sizes (10.5, 12.5)
/// put stems between device pixels. GPUI sizes text in logical px and does
/// not expose the scale where `text_size` is set, so pixel snapping is by
/// size choice.
///
/// Windows follows the Windows 11 (Fluent) type ramp: Caption 12, Body 14,
/// Body Strong 14 semibold. Even sizes are whole at 100/150/200%
/// (12 -> 18 px, 14 -> 21 px at 150%). The Mac's 11/12/13 pt read larger
/// than the same logical px in Segoe UI, so copying them made Windows text
/// small and hard to read.
///
/// Small labels: section titles, badges, hints, menu group headers.
pub const TEXT_CAPTION: f32 = if cfg!(target_os = "macos") {
    11.0
} else {
    12.0
};
/// Secondary lines: subtitles, chips, status, menu items.
pub const TEXT_SECONDARY: f32 = 12.0;
/// Row labels and body copy. Weight 400 (500 for controls).
pub const TEXT_BODY: f32 = if cfg!(target_os = "macos") {
    13.0
} else {
    14.0
};
/// Card and preset names. Use with `FontWeight::SEMIBOLD`.
pub const TEXT_HEADING: f32 = if cfg!(target_os = "macos") {
    13.0
} else {
    14.0
};
/// Window titles in every titlebar. Use with `FontWeight::SEMIBOLD`.
pub const TEXT_TITLE: f32 = if cfg!(target_os = "macos") {
    13.0
} else {
    14.0
};

/// Inter's four static weights, registered once at startup by [`load_fonts`].
/// Mac only: Windows uses the system Segoe UI Variable.
#[cfg(target_os = "macos")]
const FONTS: [&[u8]; 4] = [
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Inter-Bold.ttf"),
];

/// Registers the bundled Inter faces. Call before the first window opens,
/// or the first frame lays out in the fallback face.
#[cfg(target_os = "macos")]
pub fn load_fonts(cx: &gpui::App) -> anyhow::Result<()> {
    cx.text_system()
        .add_fonts(FONTS.iter().map(|font| (*font).into()).collect())
}

/// Root text style: the [`pick_ui_font`] family at the Mac's 1.2 line box,
/// body size. Every window root calls this once; children inherit it.
pub fn ui_text<E: Styled>(element: E) -> E {
    element
        .font_family(*UI_FAMILY.get().unwrap_or(&UI_FONT))
        .text_size(u(TEXT_BODY))
        .line_height(relative(LINE))
}

/// `monospacedDigit()`: tabular figures, so counters do not jitter.
pub fn tabular() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

/// Hotkey chords, wherever they are drawn as keys. Cascadia Mono ships with
/// Windows 11 and not with macOS, where the name fell through to a
/// proportional face and the chords lost the column they are supposed to
/// line up in. Menlo has been on every Mac since 10.6.
pub const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Cascadia Mono"
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_surface_is_neutral_or_cool() {
        // Surfaces carry a slight cool tint or none. A warm (red/yellow) cast
        // here would be invisible in review and obvious on screen.
        for (name, colour) in [
            ("bg_body", bg_body()),
            ("bg_titlebar", bg_titlebar()),
            ("bg_card", bg_card()),
            ("bg_hover", bg_hover()),
            ("bg_titlebar_hover", bg_titlebar_hover()),
            ("bg_track", bg_track()),
            ("bg_well", bg_well()),
            ("bg_pill_off", bg_pill_off()),
            ("border_card", border_card()),
            ("text_primary", text_primary()),
            ("text_label", text_label()),
            ("text_muted", text_muted()),
            ("text_off", text_off()),
            ("text_pill", text_pill()),
            ("thumb_from", thumb_from()),
            ("thumb_to", thumb_to()),
            ("thumb_badge", thumb_badge()),
            ("thumb_scrim", thumb_scrim()),
            ("thumb_action", thumb_action()),
            ("thumb_action_hover", thumb_action_hover()),
        ] {
            let rgb = colour.to_rgb();
            assert!(
                rgb.b + 1e-3 >= rgb.r && rgb.b + 1e-3 >= rgb.g,
                "{name} is warm: {rgb:?}"
            );
        }
    }

    #[test]
    fn titlebar_is_lighter_than_body() {
        assert!(
            bg_titlebar().l > bg_body().l,
            "the titlebar must read as a step up from the body — that step is the separator"
        );
    }

    #[test]
    fn a_pill_is_capped_not_rounded() {
        // `RADIUS_PILL` is larger than any pill is tall, so a pill has to clamp
        // to half its own height or the caps stop being semicircles.
        assert_eq!(pill_radius(CHIP_H), 13.0);
        assert!(
            pill_radius(CHIP_H) > RADIUS,
            "a pill is rounder than a card"
        );
    }

    #[test]
    fn a_focus_ring_leaves_a_gap_and_paints_it_last() {
        let ring = focus_ring(bg_body(), 2.0);
        // Accent first so the spacer lands on top of it: reversed, the wider
        // accent would cover the gap and the ring would sit on the control.
        assert_eq!(ring[0].color, accent(), "accent is painted first");
        assert_eq!(ring[0].spread_radius, u(4.0), "2 of gap, 2 of ring");
        assert_eq!(ring[1].color, bg_body(), "the gap, painted over it");
        assert_eq!(ring[1].spread_radius, u(2.0));
        assert!(
            ring.iter()
                .all(|shadow| shadow.blur_radius == px(0.0) && !shadow.inset),
            "a ring is a hard edge outside the control, not a glow under it"
        );

        // The switch takes the extra pixel of air the design gives it, and the
        // ring stays 2px wide rather than growing with the gap.
        let switch = focus_ring(bg_card(), 3.0);
        assert_eq!(switch[1].spread_radius, u(3.0), "3 of gap");
        assert_eq!(switch[0].spread_radius, u(5.0), "3 of gap, still 2 of ring");
    }

    #[test]
    fn recessed_is_an_inset_shadow_with_blur() {
        let recessed = recessed();
        assert!(
            recessed[0].inset,
            "recessed must be inset or it is a drop shadow"
        );
        assert!(
            recessed[0].blur_radius > px(0.0),
            "a recess with a hard edge is a border, not a recess"
        );
    }
}
