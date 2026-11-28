//! The settings controls, and the row they sit in.
//!
//! Drawn after the Mac's small controls (`.controlSize(.small)`): a glass
//! card holds rows of a label and one control, split by hairline dividers.
//! Nothing carries a 2px border - the Mac glass has no stroke, only a faint
//! rim - so fills and the 1px rim do the work.
//!
//! Like [`crate::menu`], nothing here owns state. Each function hands back the
//! element and the caller attaches `on_click` and passes in what is currently
//! true, which is what lets one `select` serve the frame rate, the quality and
//! the dithering without three copies of it.

use gpui::{FontWeight, Role, SharedString, Toggled, Transformation, div, prelude::*, svg};

use crate::i18n::t;
use crate::icons::Icon;
use crate::theme;

/// The smallest a settings row gets. Mac `frame(minHeight: 34)`; a row with a
/// sub-line grows past it (15 + 1 + 13 = 29 still fits).
const ROW_MIN_H: f32 = theme::ROW_MIN_H;
/// Label to control. Mac `HStack(spacing: 12)`.
const ROW_GAP: f32 = theme::ROW_GAP;
/// Label to its sub-line. Mac `VStack(spacing: 1)`.
const SUB_GAP: f32 = 1.0;

/// Mac `Divider().opacity(0.3)` between rows: white at 10 %.
const DIVIDER: u32 = 0xffffff1a;

/// NSSwitch at `.small`.
const TOGGLE_W: f32 = 32.0;
const TOGGLE_H: f32 = 18.0;
const KNOB: f32 = 14.0;
/// Knob inset. The same 2px on both ends, so the travel is the track minus the
/// knob minus twice this.
const KNOB_INSET: f32 = 2.0;
/// The off track: white at 15 %.
const TOGGLE_OFF: u32 = 0xffffff26;

/// NSPopUpButton at `.small`.
const PICKER_H: f32 = 22.0;
const PICKER_PL: f32 = 8.0;
const PICKER_PR: f32 = 4.0;
const PICKER_RADIUS: f32 = 5.0;
const PICKER_CHEVRON: f32 = 9.0;

/// The shortcut recorder: a glass capsule, never narrower than a chord.
const SHORTCUT_H: f32 = 24.0;
const SHORTCUT_MIN_W: f32 = 78.0;
const SHORTCUT_PX: f32 = 10.0;

/// A small glass button (`Open`, `Reset`).
const BUTTON_H: f32 = 22.0;
const BUTTON_PX: f32 = 10.0;

/// The one warm colour in a neutral system, and only ever on text. Lightened
/// well past a signal red so it stays readable on a near-black row.
const DANGER: u32 = 0xff8a8a;

/// A preset card. Mac `padding(11)`, `minHeight: 96`, radius 14.
const PRESET_PAD: f32 = 11.0;
const PRESET_MIN_H: f32 = 96.0;
const PRESET_GAP: f32 = 6.0;
const PRESET_ICON: f32 = 16.0;
/// A selected card is tinted with the accent at 30 %.
const PRESET_TINT: f32 = 0.3;

/// One row of a settings card.
///
/// `sub` is the consequence of the setting, never a restatement of its name.
/// No padding and no hover fill: the card carries the 12px inset, and the Mac
/// row has no hover state.
pub fn row(
    id: &'static str,
    label: impl Into<SharedString>,
    sub: Option<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .min_h(theme::u(ROW_MIN_H))
        // Two-line rows are taller than the minimum; 6 above and below keeps
        // the sub-line's descenders off the divider.
        .py(theme::u(6.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::u(ROW_GAP))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::u(SUB_GAP + 1.0))
                .child(
                    div()
                        .truncate()
                        .text_size(theme::u(theme::TEXT_BODY))
                        .text_color(theme::text_primary())
                        .child(label.into()),
                )
                .children(sub.map(|sub| {
                    div()
                        .truncate()
                        .text_size(theme::u(theme::TEXT_CAPTION))
                        .text_color(theme::text_secondary())
                        .child(sub)
                })),
        )
}

/// The hairline between two rows of a card.
pub fn divider() -> gpui::Div {
    div().h(theme::u(1.0)).flex_none().bg(gpui::rgba(DIVIDER))
}

/// A section card: glass, 1px rim, radius 14, 12/6 inset, 2 between rows
/// (Mac `VStack(spacing: 2)`).
pub fn card() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::u(2.0))
        .px(theme::u(12.0))
        .py(theme::u(6.0))
        .rounded(theme::u(theme::RADIUS_LG))
        .bg(theme::glass())
        .border(theme::u(theme::BORDER))
        .border_color(theme::glass_edge())
}

/// A section title outside its card: `CAPTURE`, 10 semibold secondary,
/// inset 10 to line up with the card's rounded corner.
pub fn section_title(label: &str) -> gpui::Div {
    div()
        .pl(theme::u(10.0))
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_secondary())
        .child(label.to_uppercase())
}

/// A group heading inside an Advanced card: `Video`, `Audio`.
pub fn subhead(label: &str) -> gpui::Div {
    div()
        .pt(theme::u(8.0))
        .pb(theme::u(2.0))
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_secondary())
        .child(label.to_string())
}

/// A toggle. On is an accent track, off a faint white one; the knob is white
/// in both, as NSSwitch draws it.
pub fn toggle(id: &'static str, label: &'static str, on: bool) -> gpui::Stateful<gpui::Div> {
    toggle_enabled(id, label, on, true)
}

/// A toggle that, when not `enabled`, is drawn at 40% and takes no focus.
pub fn toggle_enabled(
    id: &'static str,
    label: &'static str,
    on: bool,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let alpha = if enabled { 1.0 } else { 0.4 };
    let track: gpui::Hsla = if on {
        theme::accent()
    } else {
        gpui::rgba(TOGGLE_OFF).into()
    };
    div()
        .id(id)
        .accessibility_id(id)
        .when(enabled, |toggle| {
            toggle.focusable().tab_stop(true).cursor_pointer()
        })
        .role(Role::Switch)
        .aria_label(label)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .aria_keyshortcuts("Space")
        .relative()
        .flex_none()
        .w(theme::u(TOGGLE_W))
        .h(theme::u(TOGGLE_H))
        .rounded(theme::u(theme::RADIUS_PILL))
        // A ring rather than a border: an accent border inside an accent fill
        // is not a focus ring, and a border would push the knob off its inset.
        .focus_visible(|style| style.shadow(theme::focus_ring(theme::bg_card(), 3.0)))
        .bg(track.opacity(alpha))
        .child(
            div()
                .absolute()
                .top(theme::u(KNOB_INSET))
                .left(theme::u(if on {
                    TOGGLE_W - KNOB - KNOB_INSET
                } else {
                    KNOB_INSET
                }))
                .size(theme::u(KNOB))
                .rounded(theme::u(theme::RADIUS_PILL))
                .bg(gpui::white().opacity(alpha)),
        )
}

/// A select, drawn as the Mac's small pop-up: the value and a 9px chevron.
/// Shows the value, never the setting's name: the row already carries that.
pub fn select(
    id: &'static str,
    label: &'static str,
    value: impl Into<SharedString>,
    open: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        // Named, so the arrow keys can be bound to the pill and nowhere else:
        // Down on a settings screen that is not a menu should scroll it.
        .key_context("RapidCapSelect")
        .role(Role::ComboBox)
        .aria_label(label)
        .aria_expanded(open)
        .aria_keyshortcuts("Enter Space Up Down Home End")
        .flex_none()
        .h(theme::u(PICKER_H))
        .line_height(theme::u(PICKER_H))
        .pl(theme::u(PICKER_PL))
        .pr(theme::u(PICKER_PR))
        .flex()
        .items_center()
        .gap(theme::u(4.0))
        .rounded(theme::u(PICKER_RADIUS))
        .bg(theme::glass())
        .cursor_pointer()
        .hover(|style| style.bg(theme::glass_hover()))
        .active(|style| style.bg(theme::glass_pressed()))
        .focus_visible(|style| style.shadow(theme::focus_ring(theme::bg_card(), 2.0)))
        .text_size(theme::u(theme::TEXT_CAPTION))
        .text_color(theme::text_primary())
        .child(value.into())
        .child(Icon::Chevron.element(theme::u(PICKER_CHEVRON), theme::text_secondary()))
}

/// The panel's segmented track: 2px pad, 2px between slots, no border.
/// Caller fills it with [`segment`].
pub fn segmented(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::RadioGroup)
        .flex_none()
        .flex()
        .items_center()
        .p(theme::u(theme::SEG_PAD))
        .gap(theme::u(theme::SEG_PAD))
        .rounded(theme::u(theme::RADIUS_PILL))
        .bg(theme::glass())
}

/// One slot of a [`segmented`] track. Selected is an accent fill with white
/// text; the rest are secondary text on the track.
pub fn segment(
    id: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::RadioButton)
        .aria_label(label.clone())
        .aria_toggled(if selected {
            Toggled::True
        } else {
            Toggled::False
        })
        .aria_keyshortcuts("Enter Space")
        .h(theme::u(theme::SEG_H))
        .line_height(theme::u(theme::SEG_H))
        .px(theme::u(theme::SEG_PX))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        .cursor_pointer()
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .focus_visible(|style| style.shadow(theme::focus_ring(theme::bg_card(), 2.0)))
        .map(|slot| {
            if selected {
                slot.bg(theme::accent()).text_color(gpui::white())
            } else {
                slot.text_color(theme::text_secondary())
                    .hover(|style| style.bg(theme::glass_hover()))
                    .active(|style| style.bg(theme::glass_pressed()))
            }
        })
        .child(label)
}

/// A small glass capsule button: `Open` beside the capture folder, `Reset`.
/// `danger` only recolours the text - a filled red button reads as the
/// primary action of the screen, which destroying every setting is not.
pub fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_keyshortcuts("Enter Space")
        .flex_none()
        .h(theme::u(BUTTON_H))
        .line_height(theme::u(BUTTON_H))
        .px(theme::u(BUTTON_PX))
        .flex()
        .items_center()
        .rounded(theme::u(theme::RADIUS_PILL))
        .bg(theme::glass())
        .cursor_pointer()
        .hover(|style| style.bg(theme::glass_hover()))
        .active(|style| style.bg(theme::glass_pressed()))
        .focus_visible(|style| style.shadow(theme::focus_ring(theme::bg_card(), 2.0)))
        .text_size(theme::u(theme::TEXT_CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if danger {
            gpui::rgb(DANGER).into()
        } else {
            theme::text_primary()
        })
        .child(label.into())
}

/// The Mac's round glass `IconButton`: a 22px circle with an 11px glyph, used
/// in the title row (Gallery, Settings) and the preview toolbar. `label` is
/// what a screen reader says, since the button shows no text.
pub fn icon_button(
    id: &'static str,
    icon: Icon,
    label: impl Into<SharedString>,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.into())
        .aria_keyshortcuts("Enter Space")
        .flex_none()
        .size(theme::u(theme::ICON_BTN))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::glass())
        .border(theme::u(theme::BORDER))
        .border_color(theme::glass_edge())
        .cursor_pointer()
        .hover(|style| style.bg(theme::glass_hover()))
        .active(|style| style.bg(theme::glass_pressed()))
        .focus_visible(|style| style.border_color(theme::accent()))
        .child(icon.element(theme::u(theme::ICON_BTN_GLYPH), theme::text_secondary()))
        .on_click(on_click)
}

/// A shortcut field: the chord in a glass capsule, in the UI font as the Mac
/// recorder shows it.
///
/// `clash` means the OS never handed this chord over: the capsule gets an
/// amber ring and a warning glyph sits to its left. The row's sub-line says
/// the same thing in words, since colour is not one.
///
/// `recording` means the next chord pressed lands here: the capsule gets an
/// accent rim and asks for the keys. Clicking the field starts and stops it.
pub fn shortcut_field(
    id: &'static str,
    binding: impl Into<SharedString>,
    clash: bool,
    recording: bool,
) -> gpui::Stateful<gpui::Div> {
    let binding = binding.into();
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(binding.clone())
        .cursor_pointer()
        .flex_none()
        .flex()
        .items_center()
        .gap(theme::u(6.0))
        .children(
            (clash && !recording).then(|| Icon::Warning.element(theme::u(10.0), theme::warn())),
        )
        .child(
            div()
                .h(theme::u(SHORTCUT_H))
                .line_height(theme::u(SHORTCUT_H))
                .min_w(theme::u(SHORTCUT_MIN_W))
                .px(theme::u(SHORTCUT_PX))
                // The rim is always there, transparent until the chord clashes:
                // a border that came and went moved the text by 1px on every
                // side, so the warning box sat taller and wider than its
                // neighbours. Only colours change between the states.
                .border(theme::u(theme::BORDER))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::u(theme::RADIUS_PILL))
                .bg(theme::glass())
                .text_size(theme::u(theme::TEXT_SECONDARY))
                .font_weight(FontWeight::MEDIUM)
                .map(|field| {
                    if recording {
                        field
                            .text_color(theme::text_secondary())
                            .border_color(theme::accent())
                    } else if clash {
                        field
                            .text_color(theme::warn_text())
                            .border_color(theme::warn_ring())
                    } else {
                        field
                            .text_color(theme::text_primary())
                            .border_color(gpui::transparent_black())
                    }
                })
                .child(if recording {
                    SharedString::from(t("Press a shortcut..."))
                } else {
                    binding
                }),
        )
}

/// The Advanced disclosure: `ADVANCED` and a 9px chevron that points right
/// when shut and turns 90° down when open, as the Mac's `chevron.right` does.
pub fn disclosure(id: &'static str, label: &str, open: bool) -> gpui::Stateful<gpui::Div> {
    // `Icon::Chevron` is drawn pointing down; a quarter turn back points it
    // right for the shut state.
    let turn = if open {
        0.0
    } else {
        -std::f32::consts::FRAC_PI_2
    };
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.to_string())
        .aria_expanded(open)
        .aria_keyshortcuts("Enter Space")
        .flex()
        .items_center()
        .gap(theme::u(6.0))
        .cursor_pointer()
        .child(section_title(label))
        .child(
            svg()
                .path(Icon::Chevron.source())
                .size(theme::u(PICKER_CHEVRON))
                .flex_none()
                .text_color(theme::text_secondary())
                .with_transformation(Transformation::rotate(gpui::radians(turn))),
        )
}

/// One quality preset card: glyph, name, two-line tagline.
pub fn preset_card(
    id: &'static str,
    icon: Icon,
    name: &'static str,
    tagline: &'static str,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .accessibility_id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::RadioButton)
        .aria_label(name)
        .aria_toggled(if selected {
            Toggled::True
        } else {
            Toggled::False
        })
        .aria_keyshortcuts("Enter Space")
        .flex_1()
        .min_w_0()
        .min_h(theme::u(PRESET_MIN_H))
        .p(theme::u(PRESET_PAD))
        .flex()
        .flex_col()
        .gap(theme::u(PRESET_GAP))
        .rounded(theme::u(theme::RADIUS_LG))
        .border(theme::u(theme::BORDER))
        .border_color(theme::glass_edge())
        .cursor_pointer()
        .focus_visible(|style| style.border_color(theme::accent()))
        .map(|card| {
            if selected {
                card.bg(theme::glass_tint(PRESET_TINT))
            } else {
                card.bg(theme::glass())
                    .hover(|style| style.bg(theme::glass_hover()))
                    .active(|style| style.bg(theme::glass_pressed()))
            }
        })
        .child(icon.element(
            theme::u(PRESET_ICON),
            if selected {
                theme::accent()
            } else {
                theme::text_primary()
            },
        ))
        .child(
            div()
                .text_size(theme::u(theme::TEXT_HEADING))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(name),
        )
        .child(
            div()
                // Three, not two: at the Windows 12 px caption size the
                // longest tagline needs a third line in a 440-wide window.
                .line_clamp(3)
                .text_size(theme::u(theme::TEXT_CAPTION))
                .text_color(theme::text_secondary())
                .child(tagline),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_knob_sits_the_same_distance_from_both_ends() {
        // Off at 2, on at 32 - 14 - 2 = 16. Symmetric, or the toggle looks
        // wrong in exactly one of its two states and nowhere else.
        assert_eq!(KNOB_INSET, 2.0);
        assert_eq!(TOGGLE_W - KNOB - KNOB_INSET, 16.0);

        // And the same 2 above and below. The track carries no border: GPUI
        // lays absolute children out from the padding box, so a border would
        // push the knob off the edge the user actually sees.
        assert_eq!(KNOB_INSET * 2.0 + KNOB, TOGGLE_H);
    }

    #[test]
    fn every_control_fits_the_smallest_row() {
        // A row is at least 34; nothing in it may force it taller.
        for height in [
            TOGGLE_H,
            PICKER_H,
            SHORTCUT_H,
            BUTTON_H,
            theme::SEG_H + 2.0 * theme::SEG_PAD,
        ] {
            assert!(height <= ROW_MIN_H, "{height} overflows a {ROW_MIN_H} row");
        }
    }
}
