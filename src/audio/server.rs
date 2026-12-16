//! The sound server's clock (Linux): at which rates `PipeWire` (or `PulseAudio`) plays, so a song
//! goes to it at a rate it takes as it is. A song at another rate is converted once, by the
//! decoder's resampler, instead of by the decoder and then again by the server.

use std::process::{Command, Stdio};

/// The rates the sound server's clock runs at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clock {
    /// The rate it runs at unless a stream asks for one it allows.
    pub default: u32,
    /// Rates it switches to for a stream at that rate (`default.clock.allowed-rates`).
    pub allowed: Vec<u32>,
}

impl Clock {
    /// The rate to play a song at that has `rate`.
    pub fn rate_for(&self, rate: u32) -> u32 {
        if rate == self.default || self.allowed.contains(&rate) { rate } else { self.default }
    }
}

/// Ask the running sound server (programs started with their arguments one by one).
pub fn clock() -> Option<Clock> {
    let run = |program: &str, args: &[&str]| -> Option<String> {
        let out = Command::new(program).args(args).env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    run("pw-metadata", &["-n", "settings"]).and_then(|text| pipewire(&text)).or_else(|| run("pactl", &["info"]).and_then(|text| pulse(&text)))
}

/// `pw-metadata -n settings`: lines like `update: id:0 key:'clock.rate' value:'48000' type:''`.
fn pipewire(text: &str) -> Option<Clock> {
    let value = |key: &str| {
        let marker = format!("key:'{key}' value:'");
        text.lines().find_map(|line| {
            let (_, rest) = line.split_once(&marker)?;
            rest.split_once('\'').map(|(v, _)| v.trim().to_string())
        })
    };
    let rate = |v: &str| v.parse::<u32>().ok().filter(|r| (8_000..=768_000).contains(r));
    let forced = value("clock.force-rate").as_deref().and_then(rate);
    if let Some(forced) = forced {
        return Some(Clock { default: forced, allowed: Vec::new() });
    }
    let default = rate(&value("clock.rate")?)?;
    let allowed = value("clock.allowed-rates").map_or_else(Vec::new, |list| list.split(|c: char| !c.is_ascii_digit()).filter_map(rate).collect());
    Some(Clock { default, allowed })
}

/// `pactl info`: `Default Sample Specification: float32le 2ch 48000Hz`.
fn pulse(text: &str) -> Option<Clock> {
    let spec = text.lines().find_map(|line| line.strip_prefix("Default Sample Specification:"))?;
    let hz = spec.split_whitespace().find_map(|word| word.strip_suffix("Hz"))?;
    let default = hz.parse::<u32>().ok().filter(|r| (8_000..=768_000).contains(r))?;
    Some(Clock { default, allowed: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIPEWIRE: &str = "Found \"settings\" metadata 32\n\
        update: id:0 key:'log.level' value:'2' type:''\n\
        update: id:0 key:'clock.rate' value:'48000' type:''\n\
        update: id:0 key:'clock.allowed-rates' value:'[ 44100 48000 96000 ]' type:''\n\
        update: id:0 key:'clock.quantum' value:'1024' type:''\n\
        update: id:0 key:'clock.force-rate' value:'0' type:''\n";

    #[test]
    fn songs_keep_a_rate_the_server_allows_and_take_its_own_otherwise() {
        let clock = pipewire(PIPEWIRE).unwrap();
        assert_eq!(clock, Clock { default: 48_000, allowed: vec![44_100, 48_000, 96_000] });
        assert_eq!(clock.rate_for(44_100), 44_100);
        assert_eq!(clock.rate_for(96_000), 96_000);
        assert_eq!(clock.rate_for(192_000), 48_000);

        // PipeWire's own default allows only its rate: everything is converted to it once
        let plain = pipewire(&PIPEWIRE.replace("[ 44100 48000 96000 ]", "[ 48000 ]")).unwrap();
        assert_eq!(plain.rate_for(44_100), 48_000);
        assert_eq!(plain.rate_for(48_000), 48_000);

        let forced = pipewire(&PIPEWIRE.replace("force-rate' value:'0'", "force-rate' value:'44100'")).unwrap();
        assert_eq!(forced.rate_for(96_000), 44_100);
        assert_eq!(forced.rate_for(44_100), 44_100);
    }

    #[test]
    fn pulseaudio_and_nonsense_are_read_safely() {
        let info = "Server Name: PulseAudio (on PipeWire 1.2.7)\nDefault Sample Specification: float32le 2ch 44100Hz\nDefault Channel Map: front-left,front-right\n";
        assert_eq!(pulse(info), Some(Clock { default: 44_100, allowed: Vec::new() }));
        assert_eq!(pulse("Default Sample Specification: s16le 2ch 0Hz"), None);
        assert_eq!(pipewire("update: id:0 key:'clock.rate' value:'fast' type:''"), None);
        assert_eq!(pipewire(""), None);
    }
}
