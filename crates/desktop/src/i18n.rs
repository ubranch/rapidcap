//! English and Uzbek (Latin) UI text.
//!
//! English is the source: every call site passes its English text to [`t`],
//! which hands back the Uzbek line when the UI runs in Uzbek. Text with values
//! in it uses named markers, `t("Recording {kind}").replace("{kind}", noun)`,
//! so the Uzbek line can put the value where its grammar wants it.

use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lang {
    En,
    Uz,
}

/// Decided once. `RAPIDCAP_LANG=uz|en` wins; otherwise the OS UI language.
/// Tests always run in English, so their assertions do not depend on the
/// machine they run on.
pub fn lang() -> Lang {
    static LANG: LazyLock<Lang> = LazyLock::new(|| {
        if cfg!(test) {
            return Lang::En;
        }
        match std::env::var("RAPIDCAP_LANG").as_deref() {
            Ok("uz") => Lang::Uz,
            Ok("en") => Lang::En,
            _ => os_lang(),
        }
    });
    *LANG
}

#[cfg(windows)]
fn os_lang() -> Lang {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    const LANG_UZBEK: u16 = 0x43;
    // SAFETY: no arguments, no failure mode; returns a LANGID.
    let id = unsafe { GetUserDefaultUILanguage() };
    if id & 0x3ff == LANG_UZBEK {
        Lang::Uz
    } else {
        Lang::En
    }
}

#[cfg(not(windows))]
fn os_lang() -> Lang {
    Lang::En
}

/// The UI text for `english` in the current language. Unknown text stays English.
pub fn t(english: &'static str) -> &'static str {
    match lang() {
        Lang::En => english,
        Lang::Uz => uz(english).unwrap_or(english),
    }
}

/// The Uzbek line for `english`, if the table has one.
pub fn uz(english: &str) -> Option<&'static str> {
    UZ.iter()
        .find(|(key, _)| *key == english)
        .map(|(_, text)| *text)
}

const UZ: &[(&str, &str)] = &[
    // Commands and capture kinds.
    ("Capture region", "Hududni olish"),
    ("Capture window", "Oynani olish"),
    ("Record video", "Video yozish"),
    ("Record GIF", "GIF yozish"),
    ("Pause · resume", "Pauza · davom ettirish"),
    ("Pause", "Pauza"),
    ("Resume", "Davom ettirish"),
    ("Stop", "To'xtatish"),
    ("Stop recording", "Yozishni to'xtatish"),
    ("Cancel", "Bekor qilish"),
    ("Cancel Video", "Videoni bekor qilish"),
    ("Cancel GIF", "GIF'ni bekor qilish"),
    ("Stop Video", "Videoni to'xtatish"),
    ("Stop GIF", "GIF'ni to'xtatish"),
    ("Region", "Hudud"),
    ("Window", "Oyna"),
    ("region", "hudud"),
    ("window", "oyna"),
    // States.
    ("Ready", "Tayyor"),
    ("Selecting", "Tanlanmoqda"),
    (
        "Selecting · Esc to cancel",
        "Tanlanmoqda · Esc – bekor qilish",
    ),
    ("Selected {w} × {h}", "Tanlandi: {w} × {h}"),
    ("Selected {name}", "Tanlandi: {name}"),
    ("{kind} starts in {n}", "{kind}: {n} soniyadan keyin"),
    ("Recording {kind}", "{kind} yozilmoqda"),
    ("Paused {kind}", "{kind} pauzada"),
    ("Finalizing {kind}", "{kind} saqlanmoqda"),
    ("Finalizing {kind}…", "{kind} saqlanmoqda…"),
    ("Capture failed", "Olishda xato"),
    ("Closing…", "Yopilmoqda…"),
    ("Copied", "Nusxalandi"),
    ("Saved", "Saqlandi"),
    ("Saved · {size}", "Saqlandi · {size}"),
    ("Saved — open {path}", "Saqlandi — ochish: {path}"),
    // Panel, titlebar, tray.
    ("RapidCap screen capture", "RapidCap — ekranni olish"),
    ("RapidCap Selection", "RapidCap — tanlash"),
    (
        "RapidCap recording controls",
        "RapidCap — yozish boshqaruvi",
    ),
    ("Settings", "Sozlamalar"),
    ("Recent captures", "So'nggi fayllar"),
    ("Back to the panel", "Panelga qaytish"),
    ("Open output folder", "Fayllar papkasini ochish"),
    ("Open captures folder", "Fayllar papkasini ochish"),
    ("Settings…", "Sozlamalar…"),
    ("Captures", "Fayllar"),
    ("Open {folder}", "Ochish: {folder}"),
    ("This file cannot be shown", "Bu faylni ko'rsatib bo'lmaydi"),
    ("captures", "ta fayl"),
    ("1 capture", "1 ta fayl"),
    ("Saved to", "Saqlash joyi:"),
    ("No captures match this filter", "Bu turda hali fayl yo'q"),
    ("Move to Recycle Bin", "Savatga tashlash"),
    (
        "Click a window to capture it · Esc to cancel",
        "Olish uchun oynani bosing · Esc – bekor qilish",
    ),
    (
        "Drag to select · Esc to cancel",
        "Sudrab belgilang · Esc – bekor qilish",
    ),
    ("Minimize to tray", "Trayga yashirish"),
    ("Minimize", "Yig'ish"),
    ("Close", "Yopish"),
    ("Dismiss", "Yopish"),
    ("Retry", "Qayta urinish"),
    ("Copy log", "Logni nusxalash"),
    ("Show RapidCap", "RapidCap'ni ochish"),
    ("Hide RapidCap", "RapidCap'ni yashirish"),
    ("Quit RapidCap", "RapidCap'dan chiqish"),
    ("No countdown", "Taymersiz"),
    ("{n} second countdown", "{n} soniyalik taymer"),
    // Overlay.
    // Audio.
    ("System audio", "Tizim ovozi"),
    ("Microphone", "Mikrofon"),
    ("Microphone: {device}", "Mikrofon: {device}"),
    ("No audio", "Ovozsiz"),
    ("Audio + mic", "Ovoz + mikrofon"),
    ("System audio and {device}", "Tizim ovozi va {device}"),
    (
        "{sources} — click to choose what a recording picks up",
        "{sources} — yozuv nimani olishini tanlash uchun bosing",
    ),
    ("Default playback device", "Asosiy ovoz qurilmasi"),
    ("Off", "O'chiq"),
    // Gallery.
    ("All", "Hammasi"),
    ("Images", "Rasmlar"),
    ("Copy", "Nusxalash"),
    ("Delete", "O'chirish"),
    // Preview window.
    ("Open with default app", "Standart ilovada ochish"),
    ("Play", "Ijro etish"),
    ("Playback position", "Ijro joyi"),
    ("No captures yet", "Hali fayl yo'q"),
    ("Just now", "Hozirgina"),
    ("{n} min ago", "{n} daqiqa oldin"),
    ("{n} h ago", "{n} soat oldin"),
    ("Yesterday", "Kecha"),
    // Settings.
    ("Capture", "Olish"),
    ("Countdown", "Taymer"),
    ("Copy screenshots", "Skrinshotlarni nusxalash"),
    (
        "Put each screenshot on the clipboard",
        "Har bir skrinshotni buferga nusxalash",
    ),
    (
        "It never lands in a recording either way",
        "Panel baribir yozuvga tushmaydi",
    ),
    (
        "Record what your PC plays into videos",
        "Kompyuterdagi ovozni videoga yozish",
    ),
    ("Shortcuts", "Tezkor tugmalar"),
    (
        "Hide panel while capturing",
        "Olish paytida panelni yashirish",
    ),
    ("Audio", "Ovoz"),
    ("In use by another app", "Boshqa ilova ishlatmoqda"),
    ("Used by Snipping Tool", "Snipping Tool ishlatmoqda"),
    ("Open Windows setting", "Windows sozlamasini ochish"),
    ("Print Screen", "Print Screen"),
    ("Press a shortcut...", "Tugmalarni bosing..."),
    (
        "Esc cancels · Backspace restores the default",
        "Esc bekor qiladi · Backspace asl holatga qaytaradi",
    ),
    (
        "Esc cancels · Backspace clears the shortcut",
        "Esc bekor qiladi · Backspace tugmalarni o'chiradi",
    ),
    ("Not set", "Belgilanmagan"),
    ("Click to set", "Belgilash uchun bosing"),
    ("Already used by {command}", "{command} uchun band"),
    (
        "Show notification after capture",
        "Olishdan keyin xabar ko'rsatish",
    ),
    (
        "A card in the corner with the saved file",
        "Burchakda saqlangan fayl kartasi",
    ),
    ("Screenshot copied", "Skrinshot nusxalandi"),
    ("Screenshot saved", "Skrinshot saqlandi"),
    ("Video saved", "Video saqlandi"),
    ("GIF saved", "GIF saqlandi"),
    ("Show in folder", "Papkada ko'rsatish"),
    ("Save to", "Saqlash joyi"),
    ("Open", "Ochish"),
    ("Reset all settings", "Barcha sozlamalarni tiklash"),
    (
        "Press again to reset everything",
        "Hammasini tiklash uchun yana bosing",
    ),
    ("There is no undo", "Buni qaytarib bo'lmaydi"),
    ("Reset", "Tiklash"),
    ("Confirm reset", "Tiklashni tasdiqlash"),
    ("Video frame rate", "Video kadr tezligi"),
    ("Video quality", "Video sifati"),
    ("GIF frame rate", "GIF kadr tezligi"),
    ("Dithering", "Ditering"),
    ("Audio bitrate", "Ovoz bitreyti"),
    ("Frame rate", "Kadr tezligi"),
    ("Quality", "Sifat"),
    ("Bitrate", "Bitreyt"),
    ("Advanced", "Qo'shimcha"),
    ("Before a recording starts", "Yozish boshlanishidan oldin"),
    ("Custom", "Maxsus"),
    (
        "Classic kernel, a bit grainier",
        "Klassik yadro, biroz donadorroq",
    ),
    (
        "Smooth gradients at 256 colours",
        "256 rangda silliq gradient",
    ),
    (
        "Wider kernel, a little softer",
        "Kengroq yadro, biroz yumshoqroq",
    ),
    (
        "Smallest kernel, coarser grain",
        "Eng kichik yadro, yirikroq don",
    ),
    (
        "Fixed pattern, smaller files",
        "Qat'iy naqsh, kichikroq fayllar",
    ),
    (
        "No dithering, gradients band",
        "Diteringsiz, gradient pog'onali bo'ladi",
    ),
    ("Looking for capture devices…", "Qurilmalar qidirilmoqda…"),
    (
        "No capture devices found. Plug one in and reopen this menu.",
        "Qurilma topilmadi. Qurilmani ulang va menyuni qayta oching.",
    ),
    (
        "Sharpest frames, smoothest motion",
        "Eng tiniq kadr, eng silliq harakat",
    ),
    (
        "Crisp enough, light enough",
        "Yetarlicha tiniq, yetarlicha yengil",
    ),
    (
        "Tiny files for chat and email",
        "Chat va email uchun kichik fayllar",
    ),
    ("Whole clip", "Butun klip"),
    ("Changes only", "Faqat o'zgarishlar"),
    ("Per frame", "Har kadr"),
    ("Standard", "Standart"),
    ("High", "Yuqori"),
    ("Maximum", "Maksimal"),
    ("None", "Yo'q"),
    ("Large PNGs become JPEG", "Katta PNG fayllar JPEG bo'ladi"),
    (
        "One for the clip, or one per frame",
        "Butun klipga bitta yoki har kadrga bitta",
    ),
    ("Palette", "Palitra"),
    ("Save as JPEG above", "JPEG chegarasi"),
    ("After a screenshot", "Skrinshotdan keyin"),
    ("Open editor", "Muharrirni ochish"),
    ("Copy and edit", "Nusxalash va tahrirlash"),
    ("Saving {kind}…", "{kind} saqlanmoqda…"),
    ("Screenshots", "Skrinshotlar"),
    ("System audio in videos", "Videodagi tizim ovozi"),
    ("Video", "Video"),
    ("video", "video"),
    ("{kind} in {n}", "{kind}: {n} soniyadan keyin"),
    (
        "Enter to capture · Esc to cancel",
        "Enter – olish · Esc – bekor qilish",
    ),
    // Preview trim and edit.
    ("Trim {in} – {out}", "Kesish {in} – {out}"),
    ("Save trimmed", "Kesilganini saqlash"),
    ("Saving…", "Saqlanmoqda…"),
    ("Trim failed", "Kesib bo'lmadi"),
    ("Edit", "Tahrirlash"),
    // Gallery search, delete confirm, disk warning.
    ("Search", "Qidirish"),
    ("Search captures", "Fayllarni qidirish"),
    ("Delete?", "O'chirilsinmi?"),
    ("Delete {n}?", "{n} ta o'chirilsinmi?"),
    ("Yes", "Ha"),
    ("No", "Yo'q"),
    ("Low disk space", "Diskda joy kam"),
    // Screenshot editor.
    ("Arrow", "Strelka"),
    ("Background", "Fon"),
    ("Blur", "Xiralash"),
    ("Corners", "Burchaklar"),
    ("Could not copy", "Nusxalab bo'lmadi"),
    ("Could not save", "Saqlab bo'lmadi"),
    ("Editor", "Muharrir"),
    ("Ellipse", "Ellips"),
    ("Highlighter", "Marker"),
    ("Line", "Chiziq"),
    ("Step", "Qadam"),
    ("Spotlight", "Yoritish"),
    ("Crop", "Qirqish"),
    (
        "Enter crops, Esc cancels",
        "Enter qirqadi, Esc bekor qiladi",
    ),
    ("Overwrite original", "Aslini almashtirish"),
    ("Padding", "Chekka"),
    ("Pen", "Qalam"),
    ("Rectangle", "To'rtburchak"),
    ("Redo", "Qaytarish"),
    ("Save", "Saqlash"),
    ("Saved to {name}", "{name} ga saqlandi"),
    ("Select", "Tanlash"),
    ("Shadow", "Soya"),
    ("Text", "Matn"),
    ("Undo", "Bekor qilish"),
    // Recording HUD, tray and shortcuts (Phase A: A1, A2, A8, A9).
    ("Screenshot area", "Hudud skrinshoti"),
    ("Screenshot window", "Oyna skrinshoti"),
    ("Screenshot display", "Ekran skrinshoti"),
    ("Restart recording", "Yozishni qayta boshlash"),
    ("Delete recording", "Yozuvni o'chirish"),
    ("Restart?", "Qaytadanmi?"),
    ("Cancel countdown", "Sanashni bekor qilish"),
    // Shottr phase 1: repeat area, skip countdown, Esc copies.
    ("Repeat area", "Hududni takrorlash"),
    ("Start now", "Hozir boshlash"),
    (
        "Capture the last area again, with no overlay.",
        "Oxirgi hududni qayta oladi, belgilashsiz.",
    ),
    (
        "Skip the countdown and start recording.",
        "Sanashni o'tkazib, yozishni boshlaydi.",
    ),
    ("Copy failed: {error}", "Nusxalab bo'lmadi: {error}"),
    ("Esc copies", "Esc nusxalaydi"),
    (
        "Esc in the preview copies the capture, then closes",
        "Ko'rishda Esc suratni nusxalaydi, keyin yopadi",
    ),
    ("Recent", "So'nggilar"),
    ("Open library", "Kutubxonani ochish"),
    ("Window under pointer", "Kursor ostidagi oyna"),
    (
        "Drag over the screen to capture an area.",
        "Hududni olish uchun ekranda sudrang.",
    ),
    (
        "Click a window to capture it.",
        "Oynani olish uchun ustiga bosing.",
    ),
    (
        "Start or stop a video recording.",
        "Video yozishni boshlash yoki to'xtatish.",
    ),
    (
        "Start or stop a GIF recording.",
        "GIF yozishni boshlash yoki to'xtatish.",
    ),
    (
        "Pause or resume the running recording.",
        "Joriy yozishni pauza qilish yoki davom ettirish.",
    ),
    (
        "Capture the whole display under your pointer.",
        "Kursor turgan butun ekranni olish.",
    ),
    (
        "Capture the window under your pointer, with no overlay.",
        "Kursor ostidagi oynani tanlovsiz olish.",
    ),
    (
        "Discard the take and record the same area again.",
        "Yozuvni tashlab, o'sha hududni qayta yozish.",
    ),
    (
        "Save the recording. Cancels a countdown.",
        "Yozuvni saqlash. Sanashni bekor qiladi.",
    ),
    (
        "Discard the take without saving it.",
        "Yozuvni saqlamasdan tashlash.",
    ),
    ("Close the capture without saving.", "Saqlamasdan yopish."),
    ("Copy text", "Matnni nusxalash"),
    ("Pin to screen", "Ekranga qadash"),
    (
        "Drag over text or a QR code to copy it.",
        "Matn yoki QR kod ustidan sudrang, u nusxalanadi.",
    ),
    (
        "Drag over an area to pin it above other windows.",
        "Hududni sudrang, u boshqa oynalar ustida qadaladi.",
    ),
    ("QR copied", "QR nusxalandi"),
    ("Text copied ({n} lines)", "Matn nusxalandi ({n} qator)"),
    ("No text found", "Matn topilmadi"),
    ("Save as", "Boshqacha saqlash"),
    ("Pin", "Qadash"),
    ("text", "matn"),
    ("pin", "qadash"),
    ("Measure", "O'lchash"),
    ("measure", "o'lchash"),
    (
        "Measure distances between edges on the screen.",
        "Ekrandagi chegaralar orasidagi masofani o'lchash.",
    ),
    (
        "Hover to measure · drag for a box · Shift outer · C copy · Esc close",
        "O'lchash uchun ustiga olib boring · quti uchun sudrang · Shift tashqi · C nusxa · Esc yopish",
    ),
    ("Show clicks", "Bosishlarni ko'rsatish"),
    (
        "Draw a ring at each mouse click while recording.",
        "Yozish paytida har bir sichqon bosilishida halqa chizish.",
    ),
    ("Screenshot delay", "Skrinshot kechikishi"),
    ("Countdown before the shot", "Suratdan oldin teskari sanoq"),
    (
        "Copy text failed: {error}",
        "Matnni nusxalab bo'lmadi: {error}",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCES: &[&str] = &[
        include_str!("controller.rs"),
        include_str!("controls.rs"),
        include_str!("gallery.rs"),
        include_str!("icons.rs"),
        include_str!("main.rs"),
        include_str!("menu.rs"),
        include_str!("motion.rs"),
        include_str!("overlay.rs"),
        include_str!("platform/mod.rs"),
        include_str!("platform/macos.rs"),
        include_str!("platform/windows.rs"),
        include_str!("settings_view.rs"),
        include_str!("theme.rs"),
        include_str!("thumbs.rs"),
        include_str!("tray.rs"),
        include_str!("window.rs"),
        include_str!("editor.rs"),
        include_str!("extract.rs"),
        include_str!("pin.rs"),
    ];

    /// Every literal passed straight to `t(...)`.
    fn literals(source: &str) -> Vec<&str> {
        let mut found = Vec::new();
        let mut rest = source;
        while let Some(at) = rest.find("t(\"") {
            let before = rest[..at].chars().next_back();
            let after = &rest[at + 3..];
            rest = after;
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                continue;
            }
            if let Some(end) = after.find('"') {
                found.push(&after[..end]);
            }
        }
        found
    }

    #[test]
    fn every_uzbek_line_is_written() {
        for (key, text) in UZ {
            assert!(!key.is_empty() && !text.trim().is_empty(), "{key:?}");
            let markers = |s: &str| s.matches('{').count();
            assert_eq!(markers(key), markers(text), "markers differ in {key:?}");
        }
        for (index, (key, _)) in UZ.iter().enumerate() {
            assert!(
                UZ[..index].iter().all(|(other, _)| other != key),
                "{key:?} is in the table twice"
            );
        }
    }

    #[test]
    fn every_ui_string_has_an_uzbek_line() {
        let all: Vec<&str> = SOURCES.iter().flat_map(|source| literals(source)).collect();
        assert!(all.len() > 80, "the scan found only {} calls", all.len());
        let missing: Vec<&&str> = all.iter().filter(|key| uz(key).is_none()).collect();
        assert!(missing.is_empty(), "no Uzbek line for {missing:?}");
    }

    #[test]
    fn tests_run_in_english() {
        assert_eq!(lang(), Lang::En);
        assert_eq!(t("Settings"), "Settings");
        assert_eq!(uz("Settings"), Some("Sozlamalar"));
        assert_eq!(uz("not a key"), None);
    }
}
