//! The icon set.
//!
//! One family: a `24` viewBox, `2.25` stroke, round caps and joins, no fills.
//! Four are filled by definition — the recording dot and the three transport
//! controls — because a hollow stop button reads as disabled.
//!
//! Paths are embedded rather than shipped as files: thirty tiny SVGs in an
//! assets folder is thirty chances for a path bug at runtime.

// The set is complete; surfaces adopt it phase by phase.
#![allow(dead_code)]

use std::borrow::Cow;

use gpui::{AnyElement, AssetSource, Hsla, IntoElement, Pixels, SharedString, Styled, svg};

/// An icon, identified by name. [`Icon::element`] renders it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Icon {
    // capture
    Region,
    Window,
    Video,
    Gif,
    Gallery,
    Folder,
    // transport
    Pause,
    Play,
    Stop,
    Dot,
    Clock,
    Instant,
    // audio
    AudioOff,
    AudioLow,
    AudioOn,
    Microphone,
    // chrome
    Mark,
    Settings,
    Minimize,
    Close,
    Back,
    Chevron,
    Check,
    // files
    Copy,
    Delete,
    Saved,
    Open,
    Exit,
    Warning,
    // empty states
    Viewfinder,
    Filter,
    // settings presets (Mac: sparkles, dial.medium, leaf)
    PresetStudio,
    PresetEveryday,
    PresetFeatherlight,
    // editing
    Pencil,
    Restart,
    // editor tools
    Cursor,
    Pen,
    Arrow,
    Square,
    Circle,
    Type,
    Blur,
    Highlighter,
    Line,
    Step,
    Spotlight,
    Crop,
    Undo,
    Redo,
}

impl Icon {
    /// The SVG body for this icon: everything inside the `<svg>` element.
    const fn body(self) -> &'static str {
        match self {
            Self::Region => {
                r#"<path d="M4 8V5a1 1 0 0 1 1-1h3M20 8V5a1 1 0 0 0-1-1h-3M4 16v3a1 1 0 0 0 1 1h3m12-4v3a1 1 0 0 1-1 1h-3"/>"#
            }
            Self::Window => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18"/>"#
            }
            Self::Video => {
                r#"<rect x="2.5" y="6" width="13" height="12" rx="2"/><path d="m21.5 8-6 4 6 4z"/>"#
            }
            Self::Gif => {
                r#"<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M7 5v14M17 5v14"/>"#
            }
            Self::Gallery => {
                r#"<rect x="3" y="4" width="18" height="16" rx="2"/><circle cx="8.5" cy="9.5" r="1.5"/><path d="m4 17 5-5 4 4 3-2 4 4"/>"#
            }
            Self::Folder => {
                r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#
            }
            Self::Pause => {
                r#"<rect x="7" y="5" width="3.4" height="14" rx="1.2" fill="black" stroke="none"/><rect x="13.6" y="5" width="3.4" height="14" rx="1.2" fill="black" stroke="none"/>"#
            }
            // Spans 7-17 on both axes, exactly like `Pause`, so swapping the two
            // inside a button does not shift the glyph or change its weight.
            Self::Play => r#"<path d="M7 5.5v13l10-6.5z" fill="black" stroke="none"/>"#,
            Self::Stop => {
                r#"<rect x="5" y="5" width="14" height="14" rx="2.4" fill="black" stroke="none"/>"#
            }
            Self::Dot => r#"<circle cx="12" cy="12" r="5" fill="black" stroke="none"/>"#,
            Self::Clock => r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>"#,
            Self::Instant => r#"<path d="M13 2 4.5 13H11l-1 9 8.5-11H12z"/>"#,
            Self::AudioOff => r#"<path d="M4 9h3l5-4v14l-5-4H4z"/><path d="m17 10 4 4m0-4-4 4"/>"#,
            Self::AudioLow => {
                r#"<path d="M4 9h3l5-4v14l-5-4H4z"/><path d="M17 9.5a3.5 3.5 0 0 1 0 5"/>"#
            }
            Self::AudioOn => {
                r#"<path d="M4 9h3l5-4v14l-5-4H4z"/><path d="M17 9.5a3.5 3.5 0 0 1 0 5M20 7a7 7 0 0 1 0 10"/>"#
            }
            Self::Microphone => {
                r#"<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>"#
            }
            // Two viewfinder corners leaning forward round a dot: the app
            // icon's mark (scripts/make-icon.py). The dot is a tiny stroked
            // circle, so the mark keeps to the set's no-fill rule.
            Self::Mark => {
                r#"<path d="M4.27 10.5 L5.26 5 L11.26 5"/><path d="M12.74 19 L18.74 19 L19.73 13.5"/><circle cx="12" cy="12" r="1"/>"#
            }
            Self::Settings => {
                // Six-tooth cog, SF `gearshape`: rounded teeth around a hub.
                r#"<path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/>"#
            }
            Self::Minimize => r#"<path d="M5 12h14"/>"#,
            Self::Close => r#"<path d="M6 6l12 12M18 6 6 18"/>"#,
            Self::Back => r#"<path d="M15 5l-7 7 7 7"/>"#,
            Self::Chevron => r#"<path d="m6 9 6 6 6-6"/>"#,
            Self::Check => r#"<path d="m5 12 5 5 9-10"/>"#,
            Self::Copy => {
                r#"<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a1 1 0 0 1 1-1h9"/>"#
            }
            Self::Delete => r#"<path d="M5 7h14M9 7V5h6v2M7 7l1 12h8l1-12"/>"#,
            Self::Saved => {
                r#"<rect x="4" y="3" width="16" height="18" rx="2"/><path d="m8.5 12 2.5 2.5 4.5-5"/>"#
            }
            Self::Open => {
                r#"<path d="M14.5 9.5 21 3M21 3h-5m5 0v5"/><path d="M20 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1h5"/>"#
            }
            Self::Exit => {
                r#"<path d="M9 5H6a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h3"/><path d="m15 8 4 4-4 4M19 12h-9"/>"#
            }
            Self::Warning => {
                r#"<circle cx="12" cy="12" r="9"/><path d="M12 8v5"/><circle cx="12" cy="16.5" r=".9" fill="black" stroke="none"/>"#
            }
            Self::Viewfinder => {
                r#"<path d="M3 7V5a2 2 0 0 1 2-2h2M17 3h2a2 2 0 0 1 2 2v2M21 17v2a2 2 0 0 1-2 2h-2M7 21H5a2 2 0 0 1-2-2v-2"/><path d="M7 10.5A1.5 1.5 0 0 1 8.5 9h1.25l1-1.5h2.5l1 1.5h1.25A1.5 1.5 0 0 1 17 10.5v4a1.5 1.5 0 0 1-1.5 1.5h-7A1.5 1.5 0 0 1 7 14.5z"/><circle cx="12" cy="12.5" r="2"/>"#
            }
            Self::Filter => r#"<circle cx="12" cy="12" r="9"/><path d="M8 9h8M9.5 12h5M11 15h2"/>"#,
            Self::PresetStudio => {
                r#"<path d="M9.94 15.5a2 2 0 0 0-1.44-1.44l-6.13-1.58a.5.5 0 0 1 0-.96L8.5 9.94A2 2 0 0 0 9.94 8.5l1.58-6.14a.5.5 0 0 1 .96 0l1.58 6.14a2 2 0 0 0 1.44 1.44l6.13 1.58a.5.5 0 0 1 0 .96l-6.13 1.58a2 2 0 0 0-1.44 1.44l-1.58 6.14a.5.5 0 0 1-.96 0z"/><path d="M20 3v4M22 5h-4M4 17v2M5 18H3"/>"#
            }
            Self::PresetEveryday => {
                r#"<path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/>"#
            }
            Self::PresetFeatherlight => {
                r#"<path d="M11 20A7 7 0 0 1 9.8 6.1C15.5 5 17 4.48 19 2c1 2 2 4.18 2 8 0 5.5-4.78 10-10 10Z"/><path d="M2 21c0-3 1.85-5.36 5.08-6C9.5 14.52 12 13 13 12"/>"#
            }
            Self::Pencil => {
                r#"<path d="M17 3a2.85 2.85 0 0 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/><path d="m15 5 4 4"/>"#
            }
            Self::Restart => {
                r#"<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/>"#
            }
            Self::Cursor => {
                r#"<path d="M4.037 4.688a.495.495 0 0 1 .651-.651l16 6.5a.5.5 0 0 1-.063.947l-6.124 1.58a2 2 0 0 0-1.438 1.435l-1.579 6.126a.5.5 0 0 1-.947.063z"/>"#
            }
            Self::Pen => {
                r#"<path d="M12 20h9"/><path d="M16.38 3.62a1 1 0 0 1 3 3L7.37 18.64a2 2 0 0 1-.85.5l-2.87.84a.5.5 0 0 1-.62-.62l.84-2.87a2 2 0 0 1 .5-.85z"/>"#
            }
            Self::Arrow => r#"<path d="M7 17 17 7"/><path d="M7 7h10v10"/>"#,
            Self::Square => r#"<rect x="3" y="3" width="18" height="18" rx="2"/>"#,
            Self::Circle => r#"<circle cx="12" cy="12" r="9"/>"#,
            Self::Type => r#"<path d="M4 7V4h16v3"/><path d="M9 20h6"/><path d="M12 4v16"/>"#,
            Self::Blur => {
                r#"<path d="M12 22a7 7 0 0 0 7-7c0-2-1-3.9-3-5.5s-3.5-4-4-6.5c-.5 2.5-2 4.9-4 6.5S5 13 5 15a7 7 0 0 0 7 7z"/>"#
            }
            Self::Line => r#"<path d="M5 19 19 5"/>"#,
            Self::Step => r#"<circle cx="12" cy="12" r="9"/><path d="M10.5 9 12.5 7.5v9"/>"#,
            Self::Spotlight => {
                r#"<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="12" cy="12" r="4"/>"#
            }
            Self::Crop => {
                r#"<path d="M6 2v14a2 2 0 0 0 2 2h14"/><path d="M18 22V8a2 2 0 0 0-2-2H2"/>"#
            }
            Self::Highlighter => {
                r#"<path d="m9 11-6 6v3h9l3-3"/><path d="m22 12-4.6 4.6a2 2 0 0 1-2.8 0l-5.2-5.2a2 2 0 0 1 0-2.8L14 4"/>"#
            }
            Self::Undo => {
                r#"<path d="M9 14 4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5 5.5 5.5 0 0 1-5.5 5.5H11"/>"#
            }
            Self::Redo => {
                r#"<path d="m15 14 5-5-5-5"/><path d="M20 9H9.5A5.5 5.5 0 0 0 4 14.5 5.5 5.5 0 0 0 9.5 20H13"/>"#
            }
        }
    }

    /// 2.25 on the 24 grid draws ~1.5 px at 16 px, the weight of SF Symbols
    /// `.medium` on the Mac. Minimize and close are single lines and read
    /// thin at the base weight, so they (and Check) keep their old ratio.
    const fn stroke(self) -> &'static str {
        match self {
            Self::Minimize | Self::Close => "2.4",
            Self::Check => "3",
            _ => "2.25",
        }
    }

    /// The asset path GPUI resolves this icon through.
    ///
    /// Spelled out per variant rather than built from a stem: `source` is hit
    /// once per icon per frame, and a `format!` there allocated on every one.
    const fn source_path(self) -> &'static str {
        match self {
            Self::Region => "icons/region.svg",
            Self::Window => "icons/window.svg",
            Self::Video => "icons/video.svg",
            Self::Gif => "icons/gif.svg",
            Self::Gallery => "icons/gallery.svg",
            Self::Folder => "icons/folder.svg",
            Self::Pause => "icons/pause.svg",
            Self::Play => "icons/play.svg",
            Self::Stop => "icons/stop.svg",
            Self::Dot => "icons/dot.svg",
            Self::Clock => "icons/clock.svg",
            Self::Instant => "icons/instant.svg",
            Self::AudioOff => "icons/audio-off.svg",
            Self::AudioLow => "icons/audio-low.svg",
            Self::AudioOn => "icons/audio-on.svg",
            Self::Microphone => "icons/microphone.svg",
            Self::Mark => "icons/mark.svg",
            Self::Settings => "icons/settings.svg",
            Self::Minimize => "icons/minimize.svg",
            Self::Close => "icons/close.svg",
            Self::Back => "icons/back.svg",
            Self::Chevron => "icons/chevron.svg",
            Self::Check => "icons/check.svg",
            Self::Copy => "icons/copy.svg",
            Self::Delete => "icons/delete.svg",
            Self::Saved => "icons/saved.svg",
            Self::Open => "icons/open.svg",
            Self::Exit => "icons/exit.svg",
            Self::Warning => "icons/warning.svg",
            Self::Viewfinder => "icons/viewfinder.svg",
            Self::Filter => "icons/filter.svg",
            Self::PresetStudio => "icons/preset-studio.svg",
            Self::PresetEveryday => "icons/preset-everyday.svg",
            Self::PresetFeatherlight => "icons/preset-featherlight.svg",
            Self::Pencil => "icons/pencil.svg",
            Self::Restart => "icons/restart.svg",
            Self::Cursor => "icons/cursor.svg",
            Self::Pen => "icons/pen.svg",
            Self::Arrow => "icons/arrow.svg",
            Self::Square => "icons/square.svg",
            Self::Circle => "icons/circle.svg",
            Self::Type => "icons/type.svg",
            Self::Blur => "icons/blur.svg",
            Self::Highlighter => "icons/highlighter.svg",
            Self::Line => "icons/line.svg",
            Self::Step => "icons/step.svg",
            Self::Spotlight => "icons/spotlight.svg",
            Self::Crop => "icons/crop.svg",
            Self::Undo => "icons/undo.svg",
            Self::Redo => "icons/redo.svg",
        }
    }

    /// A complete SVG document.
    ///
    /// Painted black on purpose: GPUI rasterises an SVG and then keeps only the
    /// alpha channel, tinting the mask with the element's text colour. A
    /// `currentColor` paint has no context to resolve against here and renders
    /// nothing at all — the icon silently disappears.
    pub fn to_svg(self) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round">{}</svg>"##,
            self.stroke(),
            self.body()
        )
    }

    /// The asset path GPUI resolves through [`IconAssets`].
    pub const fn source(self) -> SharedString {
        SharedString::new_static(self.source_path())
    }

    /// Render at `size` in `colour`.
    ///
    /// The colour has to be set *on the svg element itself*: GPUI reads
    /// `style.text.color` from the element being painted, and a parent's
    /// `text_color` does not populate it. Leave it unset and the icon paints
    /// nothing at all, with no warning.
    pub fn element(self, size: Pixels, colour: Hsla) -> AnyElement {
        svg()
            .path(self.source())
            .size(size)
            .flex_none()
            .text_color(colour)
            .into_any_element()
    }
}

/// Serves the embedded icon set to GPUI's SVG renderer.
///
/// Registered once with `Application::with_assets`. Without it every `svg()`
/// element silently paints nothing — the renderer resolves paths through the
/// asset source, and the default source returns `None` for everything.
pub struct IconAssets;

impl AssetSource for IconAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(ALL_ICONS
            .iter()
            .find(|icon| icon.source_path() == path)
            .map(|icon| Cow::Owned(icon.to_svg().into_bytes())))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        if path.trim_end_matches('/') != "icons" {
            return Ok(Vec::new());
        }
        Ok(ALL_ICONS.iter().map(|icon| icon.source()).collect())
    }
}

/// Every icon, in declaration order. The asset source and the tests both walk
/// this, so a new variant that is not added here fails to resolve at runtime.
pub const ALL_ICONS: [Icon; 50] = [
    Icon::Region,
    Icon::Window,
    Icon::Video,
    Icon::Gif,
    Icon::Gallery,
    Icon::Folder,
    Icon::Pause,
    Icon::Play,
    Icon::Stop,
    Icon::Dot,
    Icon::Clock,
    Icon::Instant,
    Icon::AudioOff,
    Icon::AudioLow,
    Icon::AudioOn,
    Icon::Microphone,
    Icon::Mark,
    Icon::Settings,
    Icon::Minimize,
    Icon::Close,
    Icon::Back,
    Icon::Chevron,
    Icon::Check,
    Icon::Copy,
    Icon::Delete,
    Icon::Saved,
    Icon::Open,
    Icon::Exit,
    Icon::Warning,
    Icon::Viewfinder,
    Icon::Filter,
    Icon::PresetStudio,
    Icon::PresetEveryday,
    Icon::PresetFeatherlight,
    Icon::Pencil,
    Icon::Restart,
    Icon::Cursor,
    Icon::Pen,
    Icon::Arrow,
    Icon::Square,
    Icon::Circle,
    Icon::Type,
    Icon::Blur,
    Icon::Highlighter,
    Icon::Line,
    Icon::Step,
    Icon::Spotlight,
    Icon::Crop,
    Icon::Undo,
    Icon::Redo,
];

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Icon; 50] = ALL_ICONS;

    #[test]
    fn every_icon_is_a_closed_svg_on_the_same_grid() {
        for icon in ALL {
            let svg = icon.to_svg();
            assert!(svg.starts_with("<svg"), "{icon:?} is not an svg");
            assert!(svg.ends_with("</svg>"), "{icon:?} is not closed");
            assert!(
                svg.contains(r#"viewBox="0 0 24 24""#),
                "{icon:?} is off the 24 grid"
            );
            assert!(!icon.body().is_empty(), "{icon:?} has no geometry");
        }
    }

    #[test]
    fn only_the_four_filled_icons_carry_a_fill() {
        // Filled geometry is the one exception to the outline family, so it is
        // worth failing a build over: a stray `fill` turns an outline icon into
        // a blob at 16px.
        for icon in ALL {
            let filled = icon.body().contains("fill=\"black\"");
            let expected = matches!(
                icon,
                Icon::Pause | Icon::Play | Icon::Stop | Icon::Dot | Icon::Warning
            );
            assert_eq!(filled, expected, "{icon:?} fill does not match the spec");
        }
    }

    #[test]
    fn every_icon_resolves_through_the_asset_source() {
        // The failure this guards is silent: an unresolved path paints nothing
        // and logs nothing, so a missing arm here shows up as a blank button.
        let assets = IconAssets;
        for icon in ALL {
            let loaded = assets
                .load(&icon.source())
                .expect("asset source must not error")
                .unwrap_or_else(|| panic!("{icon:?} did not resolve at {}", icon.source()));
            assert_eq!(loaded.as_ref(), icon.to_svg().as_bytes());
        }
        assert_eq!(assets.list("icons").unwrap().len(), ALL.len());
        assert!(assets.load("icons/nope.svg").unwrap().is_none());
        assert!(assets.load("fonts/thing.ttf").unwrap().is_none());
    }

    #[test]
    fn icon_names_are_unique() {
        let mut names: Vec<_> = ALL.iter().map(|icon| icon.source_path()).collect();
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count, "two icons share an asset name");
    }
}
