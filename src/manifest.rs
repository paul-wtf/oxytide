//! The stream manifests of TIDAL's playback info: where the audio of a track is, and whether we may
//! play it at all.
//!
//! Two kinds exist. A BTS manifest (JSON) names one file. A DASH manifest (MPEG-DASH XML), used for
//! hi-res, names an initialisation segment and a list of media segments that, one after the other,
//! make one fragmented MP4. Streams with any kind of encryption or DRM are refused: playing them
//! would mean getting around it.

use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::{BytesStart, Event};
use serde_json::Value;

/// A BTS manifest is a few hundred bytes; anything far bigger is not one.
pub const MAX_BTS: usize = 256 * 1024;
/// A DASH manifest of a long track lists a few hundred segments.
pub const MAX_MPD: usize = 1024 * 1024;
/// More segments than this (about 11 hours of audio at TIDAL's 4 s) is not a song.
pub const MAX_SEGMENTS: usize = 10_000;

/// Where a track's audio is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// One file.
    File(String),
    /// An initialisation segment followed by media segments, together one fragmented MP4.
    Segments { init: String, media: Vec<String> },
}

impl Default for Source {
    fn default() -> Self {
        Source::File(String::new())
    }
}

impl Source {
    /// The first address to fetch (for logs, never with its query: that holds the access token).
    pub fn host(&self) -> &str {
        let url = match self {
            Source::File(url) => url,
            Source::Segments { init, .. } => init,
        };
        url.split('?').next().unwrap_or(url)
    }
}

/// What a manifest says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub source: Source,
    /// The codec as TIDAL names it ("FLAC", "MP4A.40.2", …), upper case.
    pub codec: Option<String>,
}

/// Read a decoded manifest of the given MIME type.
pub fn parse(mime: &str, text: &str) -> Result<Manifest> {
    if mime.contains("dash") || text.trim_start().starts_with('<') {
        parse_mpd(text)
    } else {
        parse_bts(text)
    }
}

fn parse_bts(text: &str) -> Result<Manifest> {
    if text.len() > MAX_BTS {
        bail!("stream manifest too large");
    }
    let value: Value = serde_json::from_str(text).context("parsing BTS manifest")?;
    let encryption = value.get("encryptionType").and_then(Value::as_str).unwrap_or("NONE");
    if !encryption.eq_ignore_ascii_case("NONE") {
        bail!("the stream is encrypted ({encryption}); encrypted streams are not played");
    }
    if value.get("keyId").is_some_and(|k| !k.is_null() && k.as_str() != Some("")) {
        bail!("the stream is encrypted; encrypted streams are not played");
    }
    let url = value
        .get("urls")
        .and_then(Value::as_array)
        .and_then(|u| u.first())
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("no URL in stream manifest"))?;
    check_url(url)?;
    let codec = value.get("codecs").and_then(Value::as_str).map(str::to_uppercase);
    Ok(Manifest { source: Source::File(url.to_string()), codec })
}

/// Media URLs must be HTTPS (debug builds also take the local test server).
pub fn check_url(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).context("stream address is not a URL")?;
    let local = cfg!(debug_assertions) && parsed.scheme() == "http" && parsed.host_str().is_some_and(|h| h == "127.0.0.1" || h == "localhost");
    if parsed.scheme() != "https" && !local {
        bail!("stream address is not HTTPS");
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        bail!("stream address has no host");
    }
    Ok(())
}

#[derive(Default)]
struct Template {
    init: Option<String>,
    media: Option<String>,
    start: u64,
    /// Segments from the timeline (each `<S>` counts `r + 1`).
    count: u64,
}

fn attr(e: &BytesStart<'_>, name: &[u8]) -> Result<Option<String>> {
    for a in e.attributes() {
        let a = a.context("reading DASH manifest")?;
        if a.key.as_ref() == name {
            return Ok(Some(a.normalized_value(quick_xml::XmlVersion::Implicit1_0).context("reading DASH manifest")?.into_owned()));
        }
    }
    Ok(None)
}

fn parse_mpd(text: &str) -> Result<Manifest> {
    if text.len() > MAX_MPD {
        bail!("stream manifest too large");
    }
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut template: Option<Template> = None;
    let mut codec: Option<String> = None;
    let mut audio_sets = 0;
    loop {
        let event = reader.read_event().context("reading DASH manifest")?;
        let (Event::Start(e) | Event::Empty(e)) = &event else {
            if matches!(event, Event::Eof) {
                break;
            }
            continue;
        };
        match e.local_name().as_ref() {
            b"ContentProtection" => bail!("the stream is protected by DRM; such streams are not played"),
            b"AdaptationSet" => audio_sets += 1,
            b"Representation" => {
                if codec.is_some() {
                    // one track has one representation; a choice of several is not what we know
                    bail!("DASH manifest with several representations");
                }
                codec = attr(e, b"codecs")?.map(|c| c.to_uppercase());
            }
            b"SegmentTemplate" => {
                if template.is_some() {
                    bail!("DASH manifest with several segment templates");
                }
                template = Some(Template {
                    init: attr(e, b"initialization")?,
                    media: attr(e, b"media")?,
                    start: attr(e, b"startNumber")?.map(|n| n.parse()).transpose().context("bad startNumber")?.unwrap_or(1),
                    count: 0,
                });
            }
            b"S" => {
                let t = template.as_mut().ok_or_else(|| anyhow!("segment outside a template"))?;
                let repeat: i64 = attr(e, b"r")?.map(|n| n.parse()).transpose().context("bad segment repeat")?.unwrap_or(0);
                // r = -1 ("until the end") needs the duration of the period; TIDAL does not use it
                let repeat = u64::try_from(repeat).map_err(|_| anyhow!("open-ended segment repeat"))?;
                t.count = t.count.saturating_add(repeat.saturating_add(1));
                if t.count > MAX_SEGMENTS as u64 {
                    bail!("DASH manifest with too many segments");
                }
            }
            _ => {}
        }
    }
    if audio_sets != 1 {
        bail!("DASH manifest with {audio_sets} adaptation sets");
    }
    let t = template.ok_or_else(|| anyhow!("DASH manifest without a segment template"))?;
    let init = t.init.ok_or_else(|| anyhow!("DASH manifest without an initialisation segment"))?;
    let media = t.media.ok_or_else(|| anyhow!("DASH manifest without media segments"))?;
    if t.count == 0 {
        bail!("DASH manifest without segments");
    }
    if init.contains('$') || !media.contains("$Number$") {
        bail!("DASH segment template not understood");
    }
    check_url(&init)?;
    let media: Vec<String> = (t.start..t.start + t.count).map(|n| media.replace("$Number$", &n.to_string())).collect();
    check_url(&media[0])?;
    Ok(Manifest { source: Source::Segments { init, media }, codec })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MPD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" profiles="urn:mpeg:dash:profile:isoff-main:2011" type="static" mediaPresentationDuration="PT3M1.5S" minBufferTime="PT3.993S">
  <Period id="0">
    <AdaptationSet id="0" contentType="audio" mimeType="audio/mp4" segmentAlignment="true">
      <Representation id="FLAC,96000,24" codecs="flac" bandwidth="3000000" audioSamplingRate="96000">
        <SegmentTemplate timescale="96000" initialization="https://sp-ad-fa.audio.tidal.com/mediatracks/abc/0.mp4?token=x&amp;y=1" media="https://sp-ad-fa.audio.tidal.com/mediatracks/abc/$Number$.mp4?token=x&amp;y=1" startNumber="1">
          <SegmentTimeline>
            <S d="383328" r="44"/>
            <S d="120000"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    #[test]
    fn reads_a_dash_manifest() {
        let m = parse("application/dash+xml", MPD).unwrap();
        assert_eq!(m.codec.as_deref(), Some("FLAC"));
        let Source::Segments { init, media } = m.source else { panic!("not segmented") };
        assert_eq!(init, "https://sp-ad-fa.audio.tidal.com/mediatracks/abc/0.mp4?token=x&y=1");
        assert_eq!(media.len(), 46);
        assert_eq!(media[0], "https://sp-ad-fa.audio.tidal.com/mediatracks/abc/1.mp4?token=x&y=1");
        assert_eq!(media[45], "https://sp-ad-fa.audio.tidal.com/mediatracks/abc/46.mp4?token=x&y=1");
    }

    #[test]
    fn refuses_drm_encryption_and_oddities() {
        let drm = MPD.replace("<SegmentTemplate", r#"<ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc"/><SegmentTemplate"#);
        assert!(format!("{:#}", parse("application/dash+xml", &drm).unwrap_err()).contains("DRM"));
        let http = MPD.replace("https://", "http://");
        assert!(parse("application/dash+xml", &http).is_err());
        let many = MPD.replace(r#"r="44""#, r#"r="20000""#);
        assert!(parse("application/dash+xml", &many).is_err());
        let open = MPD.replace(r#"r="44""#, r#"r="-1""#);
        assert!(parse("application/dash+xml", &open).is_err());
        let huge = format!("{MPD}<!--{}-->", "x".repeat(MAX_MPD));
        assert!(parse("application/dash+xml", &huge).is_err());

        let bts = r#"{"mimeType":"audio/flac","codecs":"flac","encryptionType":"NONE","urls":["https://lgf.audio.tidal.com/x.flac?token=t"]}"#;
        let m = parse("application/vnd.tidal.bts", bts).unwrap();
        assert_eq!(m.source, Source::File("https://lgf.audio.tidal.com/x.flac?token=t".into()));
        assert_eq!(m.source.host(), "https://lgf.audio.tidal.com/x.flac");
        assert_eq!(m.codec.as_deref(), Some("FLAC"));
        let enc = bts.replace(r#""NONE""#, r#""OLD_AES""#);
        assert!(format!("{:#}", parse("application/vnd.tidal.bts", &enc).unwrap_err()).contains("encrypted"));
        let key = bts.replace(r#""urls""#, r#""keyId":"abc","urls""#);
        assert!(parse("application/vnd.tidal.bts", &key).is_err());
        let ftp = bts.replace("https://", "ftp://");
        assert!(parse("application/vnd.tidal.bts", &ftp).is_err());
    }
}
