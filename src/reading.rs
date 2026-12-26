//! the analyzer's reading of its measures: the cutoff read from its spread over the windows,
//! weighed with the grid scan, with the findings beside it

use crate::aggregate::{Measures, measures, middle, percentile, upsample_ratio};
use crate::decode::opus::OpusUse;
use crate::engine::{Measured, grid_looked_for};
use crate::flags::{Flag, findings};
use crate::grid::{self, Codec, Evidence, Family, Found, NamedBy, Scan};
use crate::limitation::{Limitation, khz, khz_exact};
use crate::thresholds::{EncoderProfile, ReadingThresholds};
use crate::window::{Step, Window};

/// the top of the band of a 48 kHz recording; a file whose band goes past it is hi-res
const HI_RES_TOP_HZ: f64 = 24_000.0;

/// Conclusion a reading comes to about a file.
///
/// # Examples
///
/// ```
/// use choon::{ReadingThresholds, Verdict};
///
/// # fn main() -> Result<(), choon::Error> {
/// # let tone = choon::fixtures::TONE.to_vec();
/// # let measured = choon::measure_bytes(tone, &choon::Settings::default())?;
/// let reading = measured.read(&ReadingThresholds::default());
/// let reads_lossy = match reading.verdict {
///   Verdict::LikelyTranscode | Verdict::MixedSources => true,
///   Verdict::Consistent | Verdict::PossiblyLossy | Verdict::Inconclusive => false,
/// };
/// println!("{}", if reads_lossy { "reads as lossy" } else { "no lossy source found" });
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Verdict {
  /// Audio whose band fits what the file claims.
  ///
  /// Nearly every window reaches the top of the claimed band without an encoder's shelf. Content
  /// that nearly everywhere stops short of the top without a sharp shelf reads as consistent
  /// too where it rolls off from [`ReadingThresholds::natural_limit`] of the top or above, with
  /// [`Limitation::EarlyRollOff`]. A file that claims a lossy codec also reads as consistent
  /// where its cutoff is at or above what an encoder at its bitrate keeps.
  Consistent,
  /// Samples that show a codec's frame grid.
  ///
  /// In a file no grid is looked for in, one that claims a lossy codec or is DSD, nearly every
  /// window stops at the same known encoder cutoff, at least half of them with a sharp shelf.
  LikelyTranscode,
  /// Audio that reads as decoded from a lossy codec in part.
  ///
  /// In a file that claims a lossless format, some of the stretches scanned carry a codec's
  /// frame grid and the others none. Elsewhere the audio is band-limited for part of the time
  /// or of the band and full band for the rest, as one low-bitrate stem mixed into a lossless
  /// track is; a file a grid is looked for in reads as possibly lossy by that alone.
  MixedSources,
  /// Cutoff that reads as lossy where no codec's frame grid shows.
  ///
  /// The cutoff alone reads as a transcode or as mixed sources. A recording filtered where an
  /// encoder cuts and a decode resampled afterwards both look like this, and so does a file
  /// whose grid scan did not run.
  PossiblyLossy,
  /// Too little audio, or measures that fit no pattern or fit two explanations.
  ///
  /// Two explanations fit:
  ///
  /// - a sharp cutoff or a step under a full band where the highest bitrates cut, which a
  ///   recording filtered when it was made shows too
  /// - a cliff at the top of a lower sample rate's band where an encoder also cuts
  /// - a lossy file's cutoff below what its bitrate keeps but too near it to call a transcode
  /// - content that rolls off gently below [`ReadingThresholds::natural_limit`] of the top, as
  ///   band-limited recordings do
  ///
  /// The summary names what fits.
  Inconclusive,
}

/// Encoder setting a cutoff matches.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct EncoderGuess {
  /// Profile whose cutoff the file's is nearest.
  pub profile: EncoderProfile,
  /// How sure the analyzer is of the match, from 0 to 1.
  pub confidence: f64,
}

/// What the analyzer makes of a file.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct Reading {
  /// Reading of the file, the cutoff weighed with the grid scan.
  pub verdict: Verdict,
  /// Reading of the cutoff alone.
  pub cutoff_verdict: Verdict,
  /// Codec frame grid the samples show.
  pub grid: Option<Found>,
  /// How sure the reading is, from 0 to [`ReadingThresholds::confidence_cap`].
  pub confidence: f64,
  /// Findings independent of the cutoff.
  pub flags: Vec<Flag>,
  /// Encoder setting the cutoff matches.
  pub encoder_guess: Option<EncoderGuess>,
  /// What the reading found, in words.
  pub summary: String,
  /// Aggregate measures.
  pub measures: Measures,
  /// What made the reading less reliable.
  #[cfg_attr(feature = "serde", serde(serialize_with = "sentences"))]
  pub limitations: Vec<Limitation>,
  /// Cutoff to mark on the spectrogram, when the content stops short of the top.
  pub cutoff_hz: Option<f64>,
}

/// the reading of the cutoff alone, before the findings independent of it are added
struct CutoffReading {
  verdict: Verdict,
  confidence: f64,
  encoder_guess: Option<EncoderGuess>,
  summary: String,
  limitations: Vec<Limitation>,
  cutoff_hz: Option<f64>,
  /// the cutoff most of the windows stop at with a sharp shelf, where they do
  shelf_hz: Option<f64>,
  /// too little audio was heard for any rule to read it
  too_little: bool,
}

/// writes limitations as the sentences a person is shown
#[cfg(feature = "serde")]
fn sentences<S: serde::Serializer>(
  limitations: &[Limitation],
  serializer: S,
) -> Result<S::Ok, S::Error> {
  serializer.collect_seq(limitations.iter().map(ToString::to_string))
}

/// a window that is not near-silent, as the reading counts it
#[derive(Clone, Copy, Debug)]
struct Seen {
  cutoff_hz: Option<f64>,
  /// it stops with an encoder's low-pass
  sharp: bool,
  seconds: f64,
  inner_shelf: Option<Step>,
  rms_dbfs: f64,
}

impl Seen {
  /// `window` as the reading counts it against a band ending at `top`: hiss or dither that just
  /// clears the cutoff line above a step at an encoder's cutoff makes the window stop at that step
  fn of(window: &Window, top: f64, thresholds: &ReadingThresholds) -> Self {
    let floor = window.inner_shelf.filter(|step| {
      window
        .cutoff_hz
        .is_some_and(|c| c >= thresholds.full_band * top)
        && step.drop >= thresholds.inner_shelf_db
        && thresholds.profile_at(step.hz).is_some()
        && step.clearance < thresholds.clear_db
    });
    match floor {
      Some(step) => Self {
        cutoff_hz: Some(step.hz),
        // a drop of this size to the floor within a few hundred hertz is a wall, whatever the
        // floor's level makes the number
        sharp: true,
        inner_shelf: None,
        rms_dbfs: window.rms_dbfs,
        seconds: window.seconds,
      },
      None => Self {
        cutoff_hz: window.cutoff_hz,
        sharp: window.sharp(thresholds),
        inner_shelf: window.inner_shelf,
        rms_dbfs: window.rms_dbfs,
        seconds: window.seconds,
      },
    }
  }
}

/// the windows that are not near-silent, as the reading counts them
struct Heard<'a> {
  windows: Vec<Seen>,
  /// the top of the band the content is judged against, in Hz
  top: f64,
  thresholds: &'a ReadingThresholds,
}

impl<'a> Heard<'a> {
  /// how many seconds of audio the windows hold, a short last one by its length. summed from
  /// zero, as an empty `sum` of floats is -0.0, which is printed with its sign
  fn seconds(&self) -> f64 {
    self.windows.iter().fold(0.0, |sum, w| sum + w.seconds)
  }

  fn share(&self, keep: impl Fn(&Seen) -> bool) -> f64 {
    let kept = self.windows.iter().filter(|w| keep(w)).count();
    kept as f64 / self.windows.len().max(1) as f64
  }

  /// the share of the windows within `cluster_hz` of `hz` that stop there with a sharp shelf
  fn sharp_share(&self, hz: f64) -> f64 {
    let cluster = self.thresholds.cluster_hz;
    let near = |w: &&Seen| w.cutoff_hz.is_some_and(|c| (c - hz).abs() <= cluster);
    let near_count = self.windows.iter().filter(near).count();
    let sharp = self.windows.iter().filter(near).filter(|w| w.sharp).count();
    sharp as f64 / near_count.max(1) as f64
  }

  fn full(&self, window: &Seen) -> bool {
    window
      .cutoff_hz
      .is_some_and(|c| c >= self.thresholds.full_band * self.top)
  }

  /// a window that stops short of the top at an encoder's cutoff, with a sharp shelf
  fn limited(&self, window: &Seen) -> Option<&'a EncoderProfile> {
    let cutoff = window.cutoff_hz?;
    (!self.full(window) && window.sharp)
      .then(|| lower_profile_at(self.thresholds, cutoff))
      .flatten()
  }

  /// where a full-band window has a step of `depth` dB or more under its top
  fn stepped(&self, window: &Seen, depth: f64) -> Option<f64> {
    let step = window.inner_shelf?;
    (self.full(window) && step.drop >= depth).then_some(step.hz)
  }

  /// a full-band window with a band-limited layer under it at an encoder's cutoff
  fn layered(&self, window: &Seen) -> Option<f64> {
    self
      .stepped(window, self.thresholds.inner_shelf_db)
      .filter(|hz| lower_profile_at(self.thresholds, *hz).is_some())
  }
}

/// the profile at `hz` when it is one below the highest bitrates: a cut where those cut is
/// also where recordings are filtered, so it is no sign of a lossy part in a mix either
fn lower_profile_at(thresholds: &ReadingThresholds, hz: f64) -> Option<&EncoderProfile> {
  thresholds
    .profile_at(hz)
    .filter(|p| p.kbps < thresholds.high_bitrate_kbps)
}

impl Measured {
  /// Reads the measures with `thresholds`.
  ///
  /// The cutoff is read from its spread over the windows, so a band-limited minority of the
  /// time or of the band reads as mixed sources.
  ///
  /// In a file that claims a lossless format, the cutoff is weighed with the scan for a
  /// codec's frame grid ([`grid`]). Only a grid calls the file a likely transcode; a cutoff
  /// that reads as lossy without one makes the file possibly lossy, whether the scan found no
  /// grid or did not run. A DSD file is read by its cutoff alone, as a lossy file is.
  ///
  /// A grid that shows in some of the stretches alone ([`Evidence::Part`]) reads as mixed
  /// sources: part of the file is consistent with a decode, and the scan cannot tell how much
  /// of it.
  ///
  /// # Examples
  ///
  /// Thresholds can come from JSON, as a profile; keys left out keep their default:
  ///
  /// ```
  /// use choon::ReadingThresholds;
  ///
  /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
  /// # let tone = choon::fixtures::TONE.to_vec();
  /// # let measured = choon::measure_bytes(tone, &choon::Settings::default())?;
  /// let thresholds: ReadingThresholds = serde_json::from_str(r#"{"sharpShelfDb": 25.0}"#)?;
  /// let reading = measured.read(&thresholds);
  /// println!("{:?}, {}", reading.verdict, reading.summary);
  /// # Ok(())
  /// # }
  /// ```
  #[tracing::instrument(level = "debug", skip_all)]
  pub fn read(&self, thresholds: &ReadingThresholds) -> Reading {
    let claimed = &self.claimed;
    let nyquist = f64::from(claimed.sample_rate) / 2.0;
    let windows: Vec<&Window> = self
      .windows
      .iter()
      .filter(|w| w.cutoff_hz.is_some())
      .collect();
    let upsample_ratio = (claimed.sample_rate > 48_000).then(|| upsample_ratio(&windows));
    let measures = measures(self, &windows, upsample_ratio);
    let median = measures.cutoff_median_hz.map(f64::from);
    let found_beside = findings(claimed, &windows, median, &measures, thresholds);
    // an upsampled file is judged against the band of the rate it was made at
    let top = found_beside.source_edge.unwrap_or(nyquist);
    let windows: Vec<Seen> = windows
      .iter()
      .map(|w| Seen::of(w, top, thresholds))
      .collect();
    let cutoffs: Vec<f64> = windows.iter().filter_map(|w| w.cutoff_hz).collect();
    let median = (!cutoffs.is_empty()).then(|| middle(&cutoffs));
    let heard = Heard {
      windows,
      top,
      thresholds,
    };
    let mut limitations = self.problems.clone();
    if self.sampled {
      limitations.push(Limitation::Sampled {
        windows: self.windows.len(),
      });
    }
    if self.channels_left_out > 0 {
      limitations.push(Limitation::ChannelsLeftOut {
        channels: claimed.channels,
      });
    }
    let mut found = verdict(&heard, median, claimed.lossless, self.bitrate_kbps);
    let heard_seconds = heard.seconds();
    if heard_seconds < thresholds.few_seconds() {
      limitations.push(Limitation::LittleAudio {
        seconds: heard_seconds,
      });
    }
    if quiet(&heard) {
      limitations.push(Limitation::Quiet);
    }
    // a lossy file read as consistent with its own bitrate stops where its own encoder cuts,
    // which needs no other explanation
    let own_cutoff = !claimed.lossless && found.verdict == Verdict::Consistent;
    if let Some(edge) = found_beside.source_edge
      && let Some(profile) = thresholds.profile_at(edge)
      && found.verdict != Verdict::MixedSources
      && !own_cutoff
      && !found.too_little
    {
      // the edge of the lower rate is also where an encoder cuts: either could be the source
      found = CutoffReading {
        verdict: Verdict::Inconclusive,
        confidence: 0.4,
        encoder_guess: Some(EncoderGuess {
          profile: profile.clone(),
          confidence: 0.4,
        }),
        summary: format!(
          "The content stops sharply at {}, both the upper limit of a {} recording and the \
         cutoff of an encoder at {}. An upsample from that rate and a transcode from that \
         encoder both fit, and the analyzer cannot tell which.",
          khz_exact(edge),
          khz_exact(edge * 2.0),
          profile
        ),
        limitations: Vec::new(),
        cutoff_hz: Some(edge),
        shelf_hz: found.shelf_hz,
        too_little: false,
      };
    }
    // only a cliff at such an edge looks like a recording made at that rate
    if found.verdict != Verdict::Consistent
      && let Some(cut) = found.cutoff_hz
      && heard.sharp_share(cut) >= 0.5
      && let Some(edge) = thresholds
        .other_rate_edges
        .iter()
        .find(|edge| (cut - edge.hz).abs() <= thresholds.cluster_hz)
    {
      limitations.push(Limitation::OtherRate {
        rate: edge.rate.clone(),
        hz: edge.hz,
      });
    }
    let cutoff_verdict = found.verdict;
    let mut grid = self
      .grid
      .as_ref()
      .and_then(|scan| grid::found(scan, thresholds));
    if let Some(grid) = &mut grid {
      grid.setting = setting(grid, &found, thresholds);
    }
    if grid_looked_for(claimed, self.dsd_rate) {
      found = weighed(found, grid.as_ref(), self.grid.as_ref(), thresholds);
    }
    limitations.extend(found.limitations);
    if let Some(he_aac) = &self.he_aac {
      // the profiles are lowpasses of encoders that code the whole band, which neither the
      // guess nor the summary can name here
      found.encoder_guess = None;
      if let Some(hz) = found.cutoff_hz {
        found.summary = format!("The decoded band reaches about {}.", khz(hz));
      }
      limitations.push(Limitation::RebuiltBand {
        hz: he_aac.core_top_hz(),
      });
    }
    if self.dsd_rate.is_some() {
      limitations.push(Limitation::Dsd {
        pcm_rate: claimed.sample_rate,
      });
    }
    Reading {
      verdict: found.verdict,
      cutoff_verdict,
      grid,
      confidence: found.confidence.min(thresholds.confidence_cap),
      flags: found_beside.flags,
      encoder_guess: found.encoder_guess,
      summary: std::iter::once(found.summary)
        .chain(found_beside.notes)
        .chain(
          OpusUse::describe(&self.opus).map(|coding| format!("Its Opus packets are {coding}.")),
        )
        .chain(self.he_aac.map(|he_aac| format!("The file is {he_aac}.")))
        .chain(
          self
            .dsd_multiple()
            .map(|multiple| format!("The file is DSD{multiple}.")),
        )
        .collect::<Vec<_>>()
        .join(" "),
      measures,
      limitations,
      cutoff_hz: found.cutoff_hz,
    }
  }
}

/// the setting to name beside the encoder of `grid`, by the cutoff `found` reads: the one of
/// the family's own profiles nearest the shelf, or the matched profile's for LAME, whose
/// cutoffs the profiles are, and for a grid of the profile's codec with no encoder named
fn setting(grid: &Found, found: &CutoffReading, thresholds: &ReadingThresholds) -> Option<String> {
  let own = found.shelf_hz.and_then(|shelf| {
    let profiles = thresholds.family_profiles.iter();
    profiles
      .filter(|profile| Some(profile.family) == grid.family)
      .filter(|profile| (profile.hz - shelf).abs() <= thresholds.cluster_hz)
      .min_by(|a, b| (a.hz - shelf).abs().total_cmp(&(b.hz - shelf).abs()))
  });
  let matched = || {
    let guess = found.encoder_guess.as_ref();
    guess
      .filter(|_| matches!(grid.family, None | Some(Family::Lame | Family::Untagged)))
      .filter(|guess| guess.profile.codec == grid.codec.to_string())
      .map(|guess| guess.profile.setting.clone())
  };
  own.map(|profile| profile.setting.clone()).or_else(matched)
}

/// the cutoff reading `found` of a file a grid is looked for in, weighed with the `grid` its
/// scan found: a grid makes a likely transcode, one in part of the file mixed sources, and a
/// cutoff that reads as lossy without one makes a doubt, whether the `scan` found none or did
/// not run
fn weighed(
  found: CutoffReading,
  grid: Option<&Found>,
  scan: Option<&Scan>,
  thresholds: &ReadingThresholds,
) -> CutoffReading {
  if let Some(grid) = grid {
    let name = grid.codec;
    let a = name.article();
    let mut limitations = found.limitations;
    // a Vorbis decode's values do not sit on AAC's steps
    let stepped = grid.quantizer.is_some() || matches!(grid.evidence, Evidence::AacSteps { .. });
    if grid.codec == Codec::Aac && !stepped {
      limitations.push(Limitation::AacGridWithoutSteps);
    }
    let evidence = match &grid.evidence {
      Evidence::Part { segments, scan } => {
        return CutoffReading {
          verdict: Verdict::MixedSources,
          confidence: thresholds.confidence_cap,
          summary: format!(
            "The samples carry {a} {name} frame grid at offset {} in {segments} of the {} \
             stretches scanned (z {:.0}), as when part of the audio was decoded from {name}. {}",
            scan.offset,
            grid::SEGMENTS,
            scan.z,
            found.summary
          ),
          limitations,
          ..found
        };
      }
      Evidence::Count(scan) => format!(
        "The samples carry {a} {name} frame grid at offset {} (z {:.0}, {} of {} stretches \
         agreeing), as audio decoded from {name} does.",
        scan.offset,
        scan.z,
        scan.segments_agreeing,
        grid::SEGMENTS,
      ),
      Evidence::CountAt { rate, scan } => format!(
        "Brought to {} kHz, the samples carry {a} {name} frame grid at offset {} (z {:.0}, {} of \
         {} stretches agreeing), as audio decoded from {name} at that rate and converted does.",
        f64::from(*rate) / 1000.0,
        scan.offset,
        scan.z,
        scan.segments_agreeing,
        grid::SEGMENTS,
      ),
      Evidence::Steps { offset, steps } => format!(
        "With granules at offset {offset}, the values of {} scalefactor bands sit on whole \
         steps of MP3's quantizer, as in audio decoded from MP3.",
        steps.whole,
      ),
      Evidence::AacSteps { offset, steps } => format!(
        "With frames at offset {offset}, the values of {} scalefactor bands sit on whole steps \
         of AAC's quantizer, as in audio decoded from AAC.",
        steps.whole,
      ),
      // the frames of whichever count passed its threshold
      Evidence::Lattice(scan) if scan.frames >= thresholds.opus_grid_frames => format!(
        "The band energies of {} frames at offset {} sit on the lattice of Opus's quantizer, as \
         in audio decoded from Opus.",
        scan.frames, scan.offset,
      ),
      Evidence::Lattice(scan) => format!(
        "The band energies of {} frames sit on the lattice of Opus's quantizer, on the frame \
         grid of an Opus decode whose start was not cut.",
        scan.uncut_frames,
      ),
      Evidence::Shifted { shifted } => {
        let (offset, frames) = shifted.most();
        format!(
          "The band energies of {frames} frames at offset {offset} sit on the lattice of \
           Opus's quantizer once one change of level is taken off them, as in audio decoded \
           from Opus and made louder or quieter."
        )
      }
      Evidence::Hybrid { hybrid } => {
        let (offset, frames, tested) = hybrid.most();
        format!(
          "The energies of the bands from 9.6 to 15.6 kHz sit on the lattice of Opus's quantizer in \
           {frames} of {tested} frames at offset {offset}, as in audio decoded from Opus in its \
           hybrid mode."
        )
      }
      Evidence::Unfiltered { unfiltered } => format!(
        "The band energies of {} frames sit on the lattice of Opus's quantizer once the pitch \
         post-filter of an Opus decoder is taken off them, on the frame grid of an Opus decode \
         whose start was not cut.",
        unfiltered.frames,
      ),
      Evidence::Short { short } => {
        let (offset, frames) = short.most();
        format!(
          "The band energies of {frames} frames of {} ms at offset {offset} sit on the lattice \
           of Opus's quantizer.",
          short.milliseconds()
        )
      }
    };
    let steps = |family: Family| {
      format!("The quantizer's steps move from band to band as {family} moves them")
    };
    let family = match grid.family.zip(grid.named_by) {
      None => String::new(),
      Some((family, NamedBy::Steps)) => format!(" {}.", steps(family)),
      Some((family, NamedBy::Offset)) => {
        format!(" The offset is the one {family} leaves in a decode whose start was not cut.")
      }
      Some((family, NamedBy::Both)) => format!(
        " {}, and the offset is the one it leaves in a decode whose start was not cut.",
        steps(family)
      ),
    };
    let quantizer = grid.quantizer.as_ref().map_or_else(String::new, |steps| {
      format!(
        " The values of {} scalefactor bands sit on whole steps of AAC's quantizer.",
        steps.whole
      )
    });
    return CutoffReading {
      verdict: Verdict::LikelyTranscode,
      confidence: thresholds.confidence_cap,
      summary: format!("{evidence}{quantizer}{family} {}", found.summary),
      limitations,
      ..found
    };
  }
  match found.verdict {
    Verdict::LikelyTranscode | Verdict::MixedSources => {
      let mut limitations = found.limitations;
      limitations.push(Limitation::CutoffWithoutGrid);
      let unconfirmed = match scan {
        Some(scan) => format!("No {} frame grid shows in the samples", scanned_for(scan)),
        None => "The samples were not scanned for a codec's frame grid".to_string(),
      };
      CutoffReading {
        verdict: Verdict::PossiblyLossy,
        confidence: 0.4,
        summary: format!(
          "{} {unconfirmed}, so the cutoff alone cannot confirm a lossy source.",
          found.summary
        ),
        limitations,
        ..found
      }
    }
    Verdict::Consistent | Verdict::Inconclusive | Verdict::PossiblyLossy => found,
  }
}

/// the codecs `scan` looked for a grid of, as a list in words: MP3's and AAC's are always
/// scanned, the others not at every rate, setting or version of the analyzer
fn scanned_for(scan: &Scan) -> String {
  let codecs: Vec<String> = [
    Some(Codec::Mp3),
    scan.mp2.as_ref().map(|_| Codec::Mp2),
    Some(Codec::Aac),
    scan.vorbis.as_ref().map(|_| Codec::Vorbis),
    scan.wma.as_ref().map(|_| Codec::Wma),
    scan.ac3.as_ref().map(|_| Codec::Ac3),
    scan.opus.as_ref().map(|_| Codec::Opus),
  ]
  .into_iter()
  .flatten()
  .map(|codec| codec.to_string())
  .collect();
  let (last, rest) = codecs
    .split_last()
    .expect("mp3 and aac are always in the list");
  format!("{} or {last}", rest.join(", "))
}

/// reads the cutoff of the non-silent windows, whose median cutoff is `median`
fn verdict(
  heard: &Heard,
  median: Option<f64>,
  lossless: bool,
  bitrate: Option<u32>,
) -> CutoffReading {
  let t = heard.thresholds;
  let count = heard.windows.len();
  let seconds = heard.seconds();
  let mut reading = CutoffReading {
    verdict: Verdict::Inconclusive,
    confidence: 0.3,
    encoder_guess: None,
    summary: String::new(),
    limitations: Vec::new(),
    cutoff_hz: median.filter(|m| *m < t.full_band * heard.top),
    shelf_hz: None,
    too_little: false,
  };
  let Some(median) = median.filter(|_| count >= t.min_windows && seconds >= t.min_seconds) else {
    reading.confidence = 0.2;
    reading.too_little = true;
    reading.summary = format!(
      "Only {seconds:.1} s of the audio is above silence; a reading needs at least {:.0} s.",
      t.min_seconds
    );
    return reading;
  };
  let near = |hz: f64| heard.share(|w| w.cutoff_hz.is_some_and(|c| (c - hz).abs() <= t.cluster_hz));
  let clustered = near(median);
  let sharp_share = heard.sharp_share(median);
  reading.shelf_hz = (clustered >= t.transcode_share && sharp_share >= 0.5).then_some(median);
  // a lossy file's own encoder cuts off too: only a cutoff well below its bitrate's counts
  let below_claim = |profile: &EncoderProfile| {
    lossless || bitrate.is_some_and(|kbps| below_bitrate(profile.kbps, kbps))
  };

  if let Some(profile) = lower_profile_at(t, median).filter(|p| below_claim(p))
    && clustered >= t.transcode_share
    && sharp_share >= 0.5
  {
    let evidence = 0.6
      * ((clustered - t.transcode_share) / (1.0 - t.transcode_share)).clamp(0.0, 1.0)
      + 0.4 * sharp_share;
    let confidence = 0.6 + 0.38 * evidence;
    reading.limitations.push(Limitation::LowestCutoffOnly);
    reading.verdict = Verdict::LikelyTranscode;
    reading.confidence = confidence;
    reading.encoder_guess = Some(EncoderGuess {
      profile: profile.clone(),
      confidence: (clustered * (0.5 + 0.5 * sharp_share)).min(t.confidence_cap),
    });
    reading.cutoff_hz = Some(median);
    reading.summary = format!(
      "{} of the time stops at {}, {} of it with a sharp shelf, where an encoder at {} cuts off.",
      percent(clustered),
      khz(median),
      percent(sharp_share),
      profile
    );
    return reading;
  }

  if let Some(profile) = t.profile_at(median).filter(|_| lossless)
    && clustered >= t.transcode_share
    && sharp_share >= 0.5
  {
    reading.cutoff_hz = Some(median);
    // past the transcode rule, this is a sharp cutoff where the highest bitrates cut
    reading.encoder_guess = Some(EncoderGuess {
      profile: profile.clone(),
      confidence: 0.4,
    });
    reading.limitations.push(Limitation::FilteredAt20Khz);
    reading.summary = format!(
      "{} of the time stops at {}, {} of it with a sharp shelf, where an encoder at {} cuts off \
       or where a recording was filtered when it was made.",
      percent(clustered),
      khz(median),
      percent(sharp_share),
      profile
    );
    return reading;
  }

  let full = heard.share(|w| heard.full(w));
  let limited: Vec<f64> = heard
    .windows
    .iter()
    .filter(|w| heard.limited(w).is_some())
    .filter_map(|w| w.cutoff_hz)
    .collect();
  let limited_share = limited.len() as f64 / count as f64;
  if limited_share >= t.mixed_share && full >= t.mixed_share {
    let at = middle(&limited);
    reading.verdict = Verdict::MixedSources;
    reading.confidence = 0.5 + 0.35 * (limited_share.min(full) / 0.5).min(1.0);
    reading.encoder_guess = t.profile_at(at).map(|p| EncoderGuess {
      profile: p.clone(),
      confidence: 0.5,
    });
    reading.cutoff_hz = Some(at);
    reading.summary = format!(
      "{} of the time is full-band; {} stops at {} with a sharp shelf, as when part of the \
       track comes from a lossy source.",
      percent(full),
      percent(limited_share),
      khz(at)
    );
    return reading;
  }
  let layers: Vec<f64> = heard
    .windows
    .iter()
    .filter_map(|w| heard.layered(w))
    .collect();
  let layered_share = layers.len() as f64 / count as f64;
  if layered_share >= t.mixed_share {
    let at = middle(&layers);
    reading.verdict = Verdict::MixedSources;
    reading.confidence = 0.5 + 0.35 * layered_share.min(1.0);
    reading.encoder_guess = t.profile_at(at).map(|p| EncoderGuess {
      profile: p.clone(),
      confidence: 0.5,
    });
    reading.cutoff_hz = Some(at);
    reading.summary = format!(
      "The content reaches the top of the band, but {} of the time has a sharp step at {}, as \
       when a band-limited layer is mixed with full-band material.",
      percent(layered_share),
      khz(at)
    );
    return reading;
  }
  // a step where the highest bitrates cut, under a band that reaches the top: a high-bitrate
  // layer, or a recording filtered at 20 kHz with something above it
  let high_steps: Vec<f64> = heard
    .windows
    .iter()
    .filter_map(|w| heard.stepped(w, t.high_step_db))
    .filter(|hz| {
      t.profile_at(*hz)
        .is_some_and(|p| p.kbps >= t.high_bitrate_kbps)
    })
    .collect();
  // the middle step is one of the steps, each at a profile, so only no steps leave it without one
  let at = middle(&high_steps);
  if high_steps.len() as f64 / count as f64 >= t.mixed_share
    && let Some(profile) = t.profile_at(at)
  {
    reading.encoder_guess = Some(EncoderGuess {
      profile: profile.clone(),
      confidence: 0.4,
    });
    reading.cutoff_hz = Some(at);
    reading.limitations.push(Limitation::FilteredAt20Khz);
    reading.summary = format!(
      "The content reaches the top of the band, but {} of the time has a sharp step at {}, \
       where an encoder at {profile} cuts off. A layer at that bitrate and a recording \
       filtered there with other material above it look the same.",
      percent(high_steps.len() as f64 / count as f64),
      khz(at)
    );
    return reading;
  }

  let open = heard.share(|w| heard.full(w) || !w.sharp);
  if open >= t.consistent_share {
    if full >= t.consistent_share {
      let windows = ((count - t.min_windows) as f64 / 100.0).min(1.0);
      let mut confidence = 0.7 + 0.25 * windows;
      if quiet(heard) {
        confidence -= 0.1;
      }
      reading.verdict = Verdict::Consistent;
      reading.confidence = confidence;
      // a step that is no encoder's cutoff can still lie under the band
      let stepped = heard
        .windows
        .iter()
        .any(|w| heard.stepped(w, t.high_step_db).is_some());
      reading.summary = format!(
        "{} of the time reaches {}, near the top of the {} band{}.",
        percent(full),
        khz(median),
        khz(heard.top),
        if stepped {
          ""
        } else {
          ", with no encoder shelf"
        }
      );
      return reading;
    }
    reading.limitations.push(Limitation::EarlyRollOff);
    if median >= t.natural_limit * heard.top {
      reading.verdict = Verdict::Consistent;
      reading.confidence = 0.7;
      reading.summary = format!(
        "The content rolls off gently from about {}, without the sharp cutoff of an encoder.",
        khz(median)
      );
      return reading;
    }
    reading.confidence = 0.4;
    // a band above what a 48 kHz recording holds is mostly empty in honest hi-res audio too
    let like = if heard.top > HI_RES_TOP_HZ {
      "as in many hi-res recordings, where microphones and instruments produce little above \
       20 kHz"
    } else {
      "as in test tones, speech, old masters and lo-fi recordings"
    };
    reading.summary = format!(
      "The content stops at about {}, well below the top of the band, without the sharp shelf \
       of an encoder, {like}.",
      khz(median)
    );
    return reading;
  }
  // a lossy file that reaches past every cutoff too low for its bitrate is judged against what
  // its own bitrate keeps, at the top of its cutoffs: its encoder's cutoff is a ceiling that
  // moves from frame to frame, and windows under it only lack high content
  if !lossless && let Some(kbps) = bitrate {
    let cutoffs: Vec<f64> = heard.windows.iter().filter_map(|w| w.cutoff_hz).collect();
    let edge = percentile(&cutoffs, t.ceiling).unwrap_or(median);
    let too_low = t
      .profiles
      .iter()
      .rev()
      .find(|p| below_claim(p))
      .map_or(0.0, |p| p.hz);
    if edge > too_low + t.cluster_hz {
      reading.cutoff_hz = Some(edge);
      let profile = t.profile_at(edge);
      if keeps_its_bitrate(t, edge, kbps) {
        reading.verdict = Verdict::Consistent;
        reading.confidence = 0.7 + 0.1 * near(edge);
        reading.summary = match profile {
          Some(profile) => format!(
            "The content stops at about {}, where an encoder at {} cuts off, at or above what \
             a file of its bitrate keeps.",
            khz(edge),
            profile
          ),
          None => format!(
            "The content reaches about {}, the top of what a file of its bitrate keeps.",
            khz(edge)
          ),
        };
        return reading;
      }
      reading.confidence = 0.4;
      reading.encoder_guess = profile.map(|p| EncoderGuess {
        profile: p.clone(),
        confidence: 0.4,
      });
      let at = profile.map_or(String::new(), |p| {
        format!(", where an encoder at {p} cuts off")
      });
      reading.summary = format!(
        "The content stops at about {}{at}: below what a file of its bitrate keeps, but not \
         low enough to call a transcode. A second lossy generation at a nearby bitrate is one \
         explanation.",
        khz(edge)
      );
      return reading;
    }
  }
  reading.summary = if sharp_share >= 0.5 && clustered >= t.transcode_share {
    format!(
      "The content stops at {} with a sharp shelf, which is not the cutoff of a common encoder.",
      khz(median)
    )
  } else {
    // what the windows show, where no rule reads it
    let cutoffs: Vec<f64> = heard.windows.iter().filter_map(|w| w.cutoff_hz).collect();
    let low = khz(percentile(&cutoffs, 0.1).unwrap_or(median));
    let high = khz(percentile(&cutoffs, 0.9).unwrap_or(median));
    let sharp = heard.share(|w| w.sharp);
    let shelf = if sharp > 0.0 {
      format!(", with a sharp shelf {} of the time", percent(sharp))
    } else {
      String::new()
    };
    if low == high {
      format!("The content stops near {low}{shelf}, which fits no one pattern.")
    } else {
      format!("The cutoff moves between {low} and {high}{shelf}, which fits no one pattern.")
    }
  };
  reading
}

/// whether a profile at `profile_kbps` cuts well below what a file of `kbps` keeps: the file's
/// bitrate is at least one and a half times the profile's
fn below_bitrate(profile_kbps: u32, kbps: u32) -> bool {
  u64::from(profile_kbps) * 3 / 2 <= u64::from(kbps)
}

/// whether a cut at `edge` keeps what a file of `kbps` does: it sits at the cutoff of a bitrate
/// no lower than the highest one up to `kbps`, or past every cutoff of that bitrate. a file below
/// every bitrate known keeps whatever it does.
fn keeps_its_bitrate(thresholds: &ReadingThresholds, edge: f64, kbps: u32) -> bool {
  let profiles = &thresholds.profiles;
  let Some(own) = profiles.iter().map(|p| p.kbps).filter(|p| *p <= kbps).max() else {
    return true;
  };
  match thresholds.profile_at(edge) {
    Some(profile) => profile.kbps >= own,
    None => profiles
      .iter()
      .filter(|p| p.kbps == own)
      .all(|p| edge > p.hz),
  }
}

/// whether the middle window is quiet
fn quiet(heard: &Heard) -> bool {
  let levels: Vec<f64> = heard.windows.iter().map(|w| w.rms_dbfs).collect();
  percentile(&levels, 0.5).is_some_and(|level| level < heard.thresholds.quiet_dbfs)
}

/// a share as a whole percentage
fn percent(share: f64) -> String {
  format!("{:.0}%", share * 100.0)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn heard<'a>(cutoffs: &[f64], thresholds: &'a ReadingThresholds) -> Heard<'a> {
    Heard {
      windows: cutoffs
        .iter()
        .map(|c| Seen {
          cutoff_hz: Some(*c),
          sharp: true,
          seconds: 1.0,
          inner_shelf: None,
          rms_dbfs: -20.0,
        })
        .collect(),
      top: 24_000.0,
      thresholds,
    }
  }

  fn spread(cuts: &[(f64, usize)]) -> Vec<f64> {
    cuts.iter().flat_map(|(c, n)| [*c].repeat(*n)).collect()
  }

  #[test]
  fn the_setting_beside_a_grid_is_its_familys_own_or_lames() {
    let thresholds = ReadingThresholds::default();
    let count = grid::CodecScan {
      offset: 0,
      z: 50.0,
      segments_agreeing: 4,
      segment_z: [12.0; grid::SEGMENTS],
      segment_offset: [0; grid::SEGMENTS],
    };
    let grid = |codec, family| Found {
      codec,
      family,
      named_by: None,
      setting: None,
      evidence: Evidence::Count(count.clone()),
      quantizer: None,
    };
    // most of the windows stop with a sharp shelf at `shelf`, where a profile was matched
    let read = |shelf: Option<f64>| CutoffReading {
      verdict: Verdict::LikelyTranscode,
      confidence: 0.9,
      encoder_guess: shelf
        .and_then(|hz| thresholds.profile_at(hz))
        .map(|profile| EncoderGuess {
          profile: profile.clone(),
          confidence: 0.9,
        }),
      summary: String::new(),
      limitations: Vec::new(),
      cutoff_hz: shelf,
      shelf_hz: shelf,
      too_little: false,
    };
    let named =
      |codec, family, shelf: f64| setting(&grid(codec, family), &read(Some(shelf)), &thresholds);
    let mp3 = |family, shelf| named(Codec::Mp3, family, shelf);
    // the profiles are LAME's cutoffs: they name the setting beside LAME and no named encoder
    for family in [None, Some(Family::Lame), Some(Family::Untagged)] {
      assert_eq!(mp3(family, 16_500.0).as_deref(), Some("~128 kbps"));
    }
    // LAME's versions cut two bitrates at 15.1 kHz, which its own profile says
    assert_eq!(
      mp3(Some(Family::Lame), 15_200.0).as_deref(),
      Some("~96-128 kbps")
    );
    assert_eq!(mp3(None, 15_200.0).as_deref(), Some("~96 kbps"));
    // Helix cuts at 16 kHz at every bitrate, and its cutoffs are not listed
    assert_eq!(mp3(Some(Family::Helix), 16_000.0), None);
    // each AAC encoder's own cutoffs name its setting, also where no profile sits
    let aac = |family, shelf| named(Codec::Aac, Some(family), shelf);
    assert_eq!(aac(Family::Ffmpeg, 17_300.0).as_deref(), Some("~128 kbps"));
    assert_eq!(
      aac(Family::FdkAac, 16_050.0).as_deref(),
      Some("~128-160 kbps")
    );
    assert_eq!(aac(Family::FdkAac, 14_300.0).as_deref(), Some("~96 kbps"));
    assert_eq!(
      aac(Family::FdkAac, 15_000.0),
      None,
      "between two of its cutoffs"
    );
    assert_eq!(aac(Family::FfmpegOrFdk, 16_000.0), None);
    assert_eq!(aac(Family::Apple, 16_000.0), None);
    // an AAC grid no encoder is named for takes no setting from LAME's profiles
    assert_eq!(named(Codec::Aac, None, 16_000.0), None);
    // without a shelf most windows stop at, nothing is named
    let unsure = setting(
      &grid(Codec::Aac, Some(Family::Ffmpeg)),
      &read(None),
      &thresholds,
    );
    assert_eq!(unsure, None);
  }

  #[test]
  fn a_bitrate_at_the_top_of_its_type_is_compared_without_overflow() {
    assert!(below_bitrate(128, 192));
    assert!(!below_bitrate(128, 191));
    assert!(!below_bitrate(u32::MAX, u32::MAX));
  }

  #[test]
  fn a_moving_cutoff_at_the_top_of_a_256_kbps_aac_is_its_own() {
    let cuts = spread(&[
      (20_000.0, 30),
      (20_500.0, 30),
      (21_000.0, 30),
      (15_500.0, 20),
    ]);
    let found = verdict(
      &heard(&cuts, &ReadingThresholds::default()),
      Some(20_250.0),
      false,
      Some(256),
    );
    assert_eq!(found.verdict, Verdict::Consistent, "{}", found.summary);
  }

  #[test]
  fn a_ceiling_too_low_for_the_bitrate_is_not_called_consistent() {
    let cuts = spread(&[(15_500.0, 40), (16_500.0, 40), (17_500.0, 40)]);
    let found = verdict(
      &heard(&cuts, &ReadingThresholds::default()),
      Some(16_500.0),
      false,
      Some(256),
    );
    assert_ne!(found.verdict, Verdict::Consistent, "{}", found.summary);
  }

  #[test]
  fn a_full_band_minority_too_small_to_mix_does_not_hide_a_transcode() {
    // a 128 kbps source in a 320 kbps MP3 with a full-band intro under the mixed-sources share
    let cuts = spread(&[(16_000.0, 88), (20_000.0, 12)]);
    let found = verdict(
      &heard(&cuts, &ReadingThresholds::default()),
      Some(16_000.0),
      false,
      Some(320),
    );
    assert_eq!(found.verdict, Verdict::LikelyTranscode, "{}", found.summary);
  }

  #[test]
  fn a_cutoff_below_its_bitrates_own_but_above_two_thirds_of_it_is_inconclusive() {
    let cuts = spread(&[(16_000.0, 100)]);
    let found = verdict(
      &heard(&cuts, &ReadingThresholds::default()),
      Some(16_000.0),
      false,
      Some(190),
    );
    assert_eq!(found.verdict, Verdict::Inconclusive, "{}", found.summary);
    assert_eq!(found.confidence, 0.4);
    let guess = found.encoder_guess.unwrap();
    assert_eq!(
      (guess.profile.to_string().as_str(), guess.confidence),
      ("MP3 ~128 kbps", 0.4)
    );
    assert!(
      found.summary.contains("second lossy generation"),
      "{}",
      found.summary
    );
    let own = verdict(
      &heard(&spread(&[(18_600.0, 100)]), &ReadingThresholds::default()),
      Some(18_600.0),
      false,
      Some(190),
    );
    assert_eq!(own.verdict, Verdict::Consistent, "{}", own.summary);
  }
}
