//! Boot splash (owner 2026-10-26: "at least show 'Loading'"): "opendm40",
//! the version, "Loading..." and a progress bar that `step` advances once per boot phase (native.rs pre_main, then
//! main.rs up to the first frame, which replaces the splash); `note` under
//! it on a slow first start (calbackup.rs rewriting a file, mostly the
//! INFO/ mirror of vdisk.rs `mirror_boot`).
//!
//! A submodule of native.rs, so its code and data are region C (.cold,
//! link-native.x `8opendm406native`): it only runs before the main loop.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::lcd;
use crate::stockfont::{self as sf, rect};
use crate::ui::{BG, DIM, FG, SEL};

/// Top of "opendm40"; the version, "Loading...", the bar and the note
/// below it at fixed offsets: the block without the note sits a little
/// above the 320-px screen's centre, with the note a little below.
const TOP: i16 = 84;
/// Progress bar: outer frame x, y, w, h (1 px DIM frame, 1 px gap).
const BAR: (i16, i16, i16, i16) = (160, TOP + 114, 160, 8);
const CUSTOM_BAR: (i16, i16, i16, i16) = (lcd::W as i16 - 88, lcd::H as i16 - 14, 80, 6);
/// `note`'s two lines: named statics, so they are region C data (a string
/// literal's section has no module path: region B).
/// At most 48 characters each (stockfont `label`'s MAXG).
static NOTE1: [u8; 46] = *b"First start after update: copying system files";
static NOTE2: [u8; 22] = *b"Later starts are fast.";
const NOTE_FONT: sf::Font = sf::SC_F16;
/// `step` calls from the splash to the first frame: pre_main's six
/// phases, then main's App::new.
pub const STEPS: u8 = 7;
#[cfg(not(test))]
const TIM13_CCR1: u32 = 0x4000_1C34;

/// SRAM (`.sram_bss`), as native.rs PHASE: the stack's headroom.
#[cfg_attr(target_os = "none", link_section = ".sram_bss")]
static STEP: AtomicU8 = AtomicU8::new(0);
/// The splash is up and `note` not drawn yet.
#[cfg_attr(target_os = "none", link_section = ".sram_bss")]
static NOTE_DUE: AtomicBool = AtomicBool::new(false);
static CUSTOM: AtomicBool = AtomicBool::new(false);

/// Draw the splash and light the backlight (at the backup-SRAM record's
/// level, else the default 55 %; App::new sets the saved level again).
#[cfg(not(test))]
pub fn show() {
    #[cfg(feature = "vdisk")]
    let custom = {
        let dev = crate::upload::spi();
        crate::bootimage::Store::locate(dev).is_some_and(|store| {
            store.draw(dev, || lcd::set_window(0, 0, lcd::W - 1, lcd::H - 1), lcd::data_panel)
        })
    };
    #[cfg(not(feature = "vdisk"))]
    let custom = false;
    #[cfg(feature = "vdisk")]
    if custom {
        draw_custom_overlay();
    }
    if !custom {
        draw();
    }
    crate::persist::init();
    // The record's word 1 (App::restore) without the CRC check: a torn
    // record only sets this level until App::new; persist::load would pull
    // an outlined copy into region B.
    let level = crate::persist::stored().map_or(55, |_| (crate::persist::word(1) & 0xFF).clamp(10, 100));
    unsafe { crate::mmio::w32(TIM13_CCR1, level) };
}

/// The splash with an empty bar (tools/ui-render draws it too).
pub fn draw() {
    CUSTOM.store(false, Ordering::Relaxed);
    STEP.store(0, Ordering::Relaxed);
    NOTE_DUE.store(true, Ordering::Relaxed);
    lcd::fill_rect(0, 0, lcd::W, lcd::H, BG);
    sf::label(sf::ASCII26, rect(0, TOP, lcd::W as i16, 30), "opendm40", FG, BG, 8, 1);
    let mut b = [0u8; 24];
    b[0] = b'v';
    let v = crate::ident::VERSION.as_bytes();
    let n = v.len().min(b.len() - 1);
    b[1..1 + n].copy_from_slice(&v[..n]);
    let ver = core::str::from_utf8(&b[..1 + n]).unwrap_or("");
    sf::label(sf::ASCII26, rect(0, TOP + 32, lcd::W as i16, 30), ver, DIM, BG, 8, 1);
    sf::label(sf::ASCII26, rect(0, TOP + 74, lcd::W as i16, 30), "Loading...", DIM, BG, 8, 1);
    bar_frame(BAR);
}

/// The image is already on the panel. Draw only the corner overlay.
#[cfg(any(feature = "vdisk", test))]
pub fn draw_custom_overlay() {
    CUSTOM.store(true, Ordering::Relaxed);
    STEP.store(0, Ordering::Relaxed);
    NOTE_DUE.store(true, Ordering::Relaxed);
    bar_frame(CUSTOM_BAR);
}

fn bar_frame((x, y, w, h): (i16, i16, i16, i16)) {
    lcd::fill_rect(x as u16, y as u16, w as u16, h as u16, DIM);
    lcd::fill_rect(x as u16 + 1, y as u16 + 1, w as u16 - 2, h as u16 - 2, BG);
}

/// One boot phase done: the bar's next part.
pub fn step() {
    let n = (STEP.load(Ordering::Relaxed) + 1).min(STEPS);
    STEP.store(n, Ordering::Relaxed);
    let (x, y, w, h) = if CUSTOM.load(Ordering::Relaxed) { CUSTOM_BAR } else { BAR };
    let inner = w - 4;
    let fill = inner * n as i16 / STEPS as i16;
    lcd::fill_rect(x as u16 + 2, y as u16 + 2, fill as u16, h as u16 - 4, SEL);
}

/// Under the bar, once while the splash is up: why this start is slow.
#[inline(never)]
pub fn note() {
    if !NOTE_DUE.swap(false, Ordering::Relaxed) {
        return;
    }
    if CUSTOM.load(Ordering::Relaxed) {
        let (x, y) = (lcd::W as i16 - 166, CUSTOM_BAR.1 - 22);
        lcd::fill_rect(x as u16, y as u16, 158, 20, BG);
        sf::label(NOTE_FONT, rect(x, y, 158, 20), "Copying files", FG, BG, 4, 1);
        return;
    }
    for (i, t) in [&NOTE1[..], &NOTE2[..]].into_iter().enumerate() {
        let t = core::str::from_utf8(t).unwrap_or("");
        sf::label(NOTE_FONT, rect(0, TOP + 140 + 26 * i as i16, lcd::W as i16, 22), t, DIM, BG, 8, 0);
    }
}

/// The first frame replaced the splash: no `note` from now on.
pub fn done() {
    NOTE_DUE.store(false, Ordering::Relaxed);
}
