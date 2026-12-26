//! The choon analyzer for a web page.
//!
//! One function over the library, exported to JavaScript by wasm-bindgen. `README.md` has the
//! JSON it takes and gives.

use choon::{
  Claimed, HeAac, MeasureThresholds, Measured, OpusUse, Reading, ReadingThresholds, Settings,
};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::wasm_bindgen;

/// the program's wording, the one file both are built from
#[path = "../../src/cli/words.rs"]
mod words;

/// what a page on another thread reads and writes while `check` runs, in the build with threads
#[cfg(feature = "threads")]
mod shared {
  use std::sync::atomic::{AtomicU32, Ordering};
  use std::sync::{Arc, LazyLock};

  use choon::Settings;
  use wasm_bindgen::prelude::wasm_bindgen;

  static PROGRESS: LazyLock<Arc<AtomicU32>> = LazyLock::new(Arc::default);
  // 32 bits wide, as JavaScript's `Atomics` writes no narrower in a shared memory
  static CANCELED: LazyLock<Arc<AtomicU32>> = LazyLock::new(Arc::default);

  /// settings that report progress at [`progress_at`] and stop once the number at
  /// [`canceled_at`] is not 0
  pub fn settings() -> Settings {
    PROGRESS.store(0, Ordering::Relaxed);
    let canceled = CANCELED.clone();
    Settings {
      progress: Some(PROGRESS.clone()),
      canceled: Some(Arc::new(move || canceled.load(Ordering::Relaxed) != 0)),
      ..Settings::default()
    }
  }

  /// Returns the address in the instance's memory of how far [`check`](crate::check) is.
  ///
  /// A 32-bit number, in thousandths of the work.
  #[wasm_bindgen(js_name = progressAt)]
  pub fn progress_at() -> usize {
    Arc::as_ptr(&PROGRESS) as usize
  }

  /// Returns the address in the instance's memory of the 32-bit number that cancels a
  /// [`check`](crate::check) once it is not 0.
  ///
  /// The analyzer only reads it: the page sets it back to 0 before the next file.
  #[wasm_bindgen(js_name = canceledAt)]
  pub fn canceled_at() -> usize {
    Arc::as_ptr(&CANCELED) as usize
  }
}

/// starts the pool of workers the grid scan runs on. JavaScript awaits it once, before `check`
#[cfg(feature = "threads")]
pub use wasm_bindgen_rayon::init_thread_pool;

#[cfg(not(feature = "threads"))]
mod shared {
  /// the defaults: on one thread nothing can read progress or cancel while `check` runs
  pub fn settings() -> choon::Settings {
    choon::Settings::default()
  }
}

/// the version of the JSON [`read`] gives. it goes up with any change to the shape, the
/// library's own of a reading included, so a page can drop what it kept of another version
const VERSION: u32 = 2;

/// what a file is measured and read with, in the shape of the program's profile
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Thresholds {
  measure: MeasureThresholds,
  reading: ReadingThresholds,
}

#[derive(Serialize)]
struct Checked<'a> {
  version: u32,
  measured: Shown<'a>,
  words: Words,
  reading: Reading,
}

/// a reading as the program words one, from the module the program words it with
#[derive(Serialize)]
struct Words {
  /// the verdict, as `likely transcode`
  verdict: &'static str,
  /// what the program puts in parentheses after the verdict, a few words each
  found: Vec<String>,
  /// what the file claims to be, as the program's `Format` line
  format: String,
  flags: Vec<&'static str>,
}

/// the fields of [`Measured`] a page shows, under the names the library writes them with, and
/// three made from it: `dsd_multiple`, the number of windows and whether the grid scan ran
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Shown<'a> {
  claimed: &'a Claimed,
  duration: f64,
  bitrate_kbps: Option<u32>,
  opus: &'a [OpusUse],
  he_aac: Option<HeAac>,
  dsd_rate: Option<u32>,
  dsd_multiple: Option<u32>,
  sampled: bool,
  window_count: usize,
  grid_scanned: bool,
}

// `check` with its error as a message in words
fn read(bytes: Vec<u8>, thresholds: &str) -> Result<String, String> {
  let thresholds = if thresholds.trim().is_empty() {
    Thresholds::default()
  } else {
    serde_json::from_str(thresholds).map_err(|e| format!("the thresholds were not read: {e}"))?
  };
  let settings = Settings {
    thresholds: thresholds.measure,
    ..shared::settings()
  };
  let measured = choon::measure_bytes(bytes, &settings).map_err(|e| e.to_string())?;
  let reading = measured.read(&thresholds.reading);
  let checked = Checked {
    version: VERSION,
    measured: Shown::of(&measured),
    words: Words::of(&measured, &reading),
    reading,
  };
  serde_json::to_string(&checked).map_err(|e| format!("the reading was not written: {e}"))
}

impl<'a> Shown<'a> {
  fn of(measured: &'a Measured) -> Self {
    Self {
      claimed: &measured.claimed,
      duration: measured.duration,
      bitrate_kbps: measured.bitrate_kbps,
      opus: &measured.opus,
      he_aac: measured.he_aac,
      dsd_rate: measured.dsd_rate,
      dsd_multiple: measured.dsd_multiple(),
      sampled: measured.sampled,
      window_count: measured.windows.len(),
      grid_scanned: measured.grid.is_some(),
    }
  }
}

impl Words {
  fn of(measured: &Measured, reading: &Reading) -> Self {
    let mut found = words::found(reading, measured.grid.is_some());
    found.extend(words::kind(
      &measured.opus,
      measured.he_aac,
      measured.dsd_multiple(),
    ));
    Self {
      verdict: words::label(reading.verdict),
      found,
      format: words::format(&measured.claimed, measured.bitrate_kbps, measured.duration),
      flags: reading
        .flags
        .iter()
        .copied()
        .map(words::flag_words)
        .collect(),
    }
  }
}

/// Measures a file's bytes in full and reads the measures, both under `thresholds`.
///
/// `thresholds` is a profile as JSON, and an empty string for the defaults. The reading comes
/// back as JSON.
///
/// # Errors
///
/// A message in words, thrown as a JavaScript `Error`: `thresholds` is not a profile, or the
/// bytes were not measured ([`choon::Error`]).
#[wasm_bindgen]
pub fn check(bytes: Vec<u8>, thresholds: &str) -> Result<String, wasm_bindgen::JsError> {
  read(bytes, thresholds).map_err(|why| wasm_bindgen::JsError::new(&why))
}

/// Returns the version of the JSON [`check`] returns.
///
/// A page asks for it before it has read a file.
#[wasm_bindgen]
pub fn version() -> u32 {
  VERSION
}
