// HDR images: gain maps (Ultra HDR JPEG, OPPO HEIC), linear light (HDR10/HLG AVIF and HEIC,
// JPEG XR, EXR, Radiance HDR), and how much brighter than SDR white the screen can show.
//
// Linear light is stored with 1.0 = SDR white, in BT.709/sRGB primaries (values outside 0..1
// allowed, like scRGB).
use std::sync::OnceLock;

/// The HDR part of a decoded image, used when the screen shows HDR
pub enum Hdr {
    /// SDR image (Decoded::rgba) plus a gain map that brightens it
    GainMap(GainMap),
    /// The image in linear light: premultiplied RGBA half floats, same size as Decoded::rgba
    Linear { width: u32, height: u32, rgba: Vec<u16> },
}

impl Hdr {
    pub fn bytes(&self) -> usize {
        match self {
            Hdr::GainMap(g) => g.rgba.len(),
            Hdr::Linear { rgba, .. } => rgba.len() * 2,
        }
    }
}

/// Gain map (ISO 21496-1 / Ultra HDR): HDR = (SDR + offset_sdr) * 2^(boost * weight) - offset_hdr,
/// boost = mix(min, max, map^(1/gamma)); weight from the screen's headroom between the capacities.
/// min, max and the capacities are log2 values.
pub struct GainMap {
    pub width: u32,
    pub height: u32,
    /// the map, RGBA8 (grey maps have r = g = b), oriented like the image
    pub rgba: Vec<u8>,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub gamma: [f32; 3],
    pub offset_sdr: [f32; 3],
    pub offset_hdr: [f32; 3],
    pub capacity_min: f32,
    pub capacity_max: f32,
}

impl GainMap {
    fn valid(&self) -> bool {
        let finite = |v: &[f32]| v.iter().all(|x| x.is_finite());
        finite(&self.min)
            && finite(&self.max)
            && finite(&self.offset_sdr)
            && finite(&self.offset_hdr)
            && self.gamma.iter().all(|g| g.is_finite() && *g > 0.0)
            && self.capacity_max.is_finite()
            && self.capacity_min.is_finite()
            && self.capacity_max > self.capacity_min
            && self.width > 0
            && self.height > 0
            && self.rgba.len() == (self.width * self.height * 4) as usize
    }

    /// How much of the gain to apply on a screen with this headroom (linear, peak / SDR white)
    pub fn weight(&self, headroom: f32) -> f32 {
        ((headroom.max(1.0).log2() - self.capacity_min) / (self.capacity_max - self.capacity_min)).clamp(0.0, 1.0)
    }

    /// Same shape as the image (the map may be smaller); false: it belongs to another orientation
    pub fn fits(&self, width: u32, height: u32) -> bool {
        let a = width as f64 / height.max(1) as f64;
        let b = self.width as f64 / self.height.max(1) as f64;
        (a / b - 1.0).abs() < 0.02
    }
}

// ---- Ultra HDR JPEG --------------------------------------------------------------------

/// The segments of a JPEG up to the image data: (marker, payload, payload offset in the file)
fn segments(bytes: &[u8]) -> Vec<(u8, &[u8], usize)> {
    let mut out = Vec::new();
    let mut i = 2;
    while i + 4 <= bytes.len() && bytes[i] == 0xFF {
        let marker = bytes[i + 1];
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 || marker == 0xFF {
            i += if marker == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if len < 2 || i + 2 + len > bytes.len() {
            break;
        }
        out.push((marker, &bytes[i + 4..i + 2 + len], i + 4));
        if marker == 0xDA {
            break; // image data follows
        }
        i += 2 + len;
    }
    out
}

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

fn xmp(bytes: &[u8]) -> Option<String> {
    segments(bytes)
        .into_iter()
        .find(|(m, d, _)| *m == 0xE1 && d.starts_with(XMP))
        .map(|(_, d, _)| String::from_utf8_lossy(&d[XMP.len()..]).into_owned())
}

/// The start of the second image of a multi-picture JPEG (MPF), the gain map in Ultra HDR
fn mpf_second_image(bytes: &[u8]) -> Option<usize> {
    let (_, data, at) = segments(bytes).into_iter().find(|(m, d, _)| *m == 0xE2 && d.starts_with(b"MPF\0"))?;
    let tiff = &data[4..];
    let base = at + 4;
    let le = tiff.get(..2)? == b"II";
    let u16_at =
        |o: usize| tiff.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |o: usize| {
        tiff.get(o..o + 4).map(|b| {
            let a = [b[0], b[1], b[2], b[3]];
            if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
        })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for k in 0..count {
        let e = ifd + 2 + 12 * k;
        if u16_at(e)? == 0xB002 {
            let entries = u32_at(e + 8)? as usize;
            let n = u32_at(e + 4)? as usize / 16;
            for j in 1..n {
                let offset = u32_at(entries + 16 * j + 8)? as usize;
                let start = base + offset;
                if offset > 0 && bytes.get(start..start + 2) == Some(&[0xFF, 0xD8]) {
                    return Some(start);
                }
            }
        }
    }
    None
}

/// An hdrgm value: an attribute (one value) or an rdf:Seq (one per channel)
fn hdrgm(xmp: &str, name: &str) -> Option<[f32; 3]> {
    let attr = format!("hdrgm:{name}=\"");
    if let Some(i) = xmp.find(&attr) {
        let rest = &xmp[i + attr.len()..];
        let v: f32 = rest[..rest.find('"')?].trim().parse().ok()?;
        return Some([v; 3]);
    }
    let open = format!("<hdrgm:{name}>");
    let i = xmp.find(&open)? + open.len();
    let body = &xmp[i..i + xmp[i..].find(&format!("</hdrgm:{name}>"))?];
    let values: Vec<f32> = body.split("<rdf:li>").skip(1).filter_map(|s| s.split('<').next()?.trim().parse().ok()).collect();
    match values.as_slice() {
        [v] => Some([*v; 3]),
        [r, g, b, ..] => Some([*r, *g, *b]),
        _ => body.split('<').next()?.trim().parse().ok().map(|v: f32| [v; 3]),
    }
}

fn decode_map(jpeg: &[u8], orientation: image::metadata::Orientation) -> Option<(u32, u32, Vec<u8>)> {
    let mut img = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?;
    img.apply_orientation(orientation);
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    Some((w, h, rgba.into_raw()))
}

/// The gain map of an Ultra HDR JPEG (Android phones). `orientation`: the image's EXIF
/// orientation, applied to the map as well.
pub fn ultra_hdr(bytes: &[u8], orientation: image::metadata::Orientation) -> Option<GainMap> {
    let start = mpf_second_image(bytes)?;
    let map = &bytes[start..];
    // the gain map's own XMP holds the parameters (older files: the primary image's)
    let meta = xmp(map).filter(|x| x.contains("hdrgm:GainMapMax")).or_else(|| xmp(bytes).filter(|x| x.contains("hdrgm:GainMapMax")))?;
    if meta.contains("hdrgm:BaseRenditionIsHDR=\"True\"") {
        return None; // HDR base image with an SDR map: not supported
    }
    let get = |name, default: f32| hdrgm(&meta, name).unwrap_or([default; 3]);
    let max = hdrgm(&meta, "GainMapMax")?;
    let (width, height, rgba) = decode_map(map, orientation)?;
    let g = GainMap {
        width,
        height,
        rgba,
        min: get("GainMapMin", 0.0),
        max,
        gamma: get("Gamma", 1.0),
        offset_sdr: get("OffsetSDR", 1.0 / 64.0),
        offset_hdr: get("OffsetHDR", 1.0 / 64.0),
        capacity_min: get("HDRCapacityMin", 0.0)[0],
        capacity_max: hdrgm(&meta, "HDRCapacityMax").map(|v| v[0]).unwrap_or(max[0].max(max[1]).max(max[2])),
    };
    g.valid().then_some(g)
}

// ---- OPPO HEIC -------------------------------------------------------------------------

/// OPPO (ColorOS) HEIC photos keep their gain map after the HEIF data: a JSON index at the end
/// lists the parts (offsets counted back from the index), among them `local.uhdr.gainmap.data`
/// (a JPEG) and `local.uhdr.gainmap.info` (20 little-endian floats: ?, min[3], max[3],
/// gamma[3], offset_sdr[3], offset_hdr[3], capacity_min, capacity_max, ...; boosts linear).
pub fn oppo_heic(bytes: &[u8]) -> Option<GainMap> {
    let tail = bytes.len().saturating_sub(64 * 1024);
    let rel = bytes[tail..].windows(10).rposition(|w| w == b"[{\"length\"")?;
    let index_at = tail + rel;
    let end = index_at + bytes[index_at..].iter().position(|&b| b == b']')?;
    let index = std::str::from_utf8(&bytes[index_at..end]).ok()?;
    let part = |name: &str| -> Option<&[u8]> {
        let obj = index.split('}').find(|o| o.contains(&format!("\"name\":\"{name}\"")))?;
        let num = |key: &str| -> Option<usize> {
            let k = format!("\"{key}\":");
            let rest = &obj[obj.find(&k)? + k.len()..];
            rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
        };
        let (offset, length) = (num("offset")?, num("length")?);
        let start = index_at.checked_sub(offset)?;
        bytes.get(start..start + length)
    };
    let info = part("local.uhdr.gainmap.info")?;
    let map = part("local.uhdr.gainmap.data")?;
    if info.len() < 72 || map.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let f = |i: usize| f32::from_le_bytes([info[4 * i], info[4 * i + 1], info[4 * i + 2], info[4 * i + 3]]);
    let three = |i: usize| [f(i), f(i + 1), f(i + 2)];
    let log = |v: [f32; 3]| v.map(|x| x.max(1e-6).log2());
    let (width, height, rgba) = decode_map(map, image::metadata::Orientation::NoTransforms)?;
    let max = log(three(4));
    let g = GainMap {
        width,
        height,
        rgba,
        min: log(three(1)),
        max,
        gamma: three(7),
        offset_sdr: three(10),
        offset_hdr: three(13),
        capacity_min: f(16).max(1.0).log2(),
        capacity_max: f(17).max(1e-6).log2(),
    };
    g.valid().then_some(g)
}

// ---- linear light ----------------------------------------------------------------------

/// Reference white of HDR10/HLG (BT.2408): 203 nits is SDR white
const REFERENCE_WHITE: f32 = 203.0;

/// PQ (SMPTE ST 2084) signal 0..1 to SDR-white-relative linear light
pub fn pq(e: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;
    let p = e.clamp(0.0, 1.0).powf(1.0 / M2);
    let nits = ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10000.0;
    nits / REFERENCE_WHITE
}

/// HLG signal to scene light 0..1 (before the display's system gamma)
fn hlg_scene(e: f32) -> f32 {
    const A: f32 = 0.178_832_77;
    const B: f32 = 0.284_668_92;
    const C: f32 = 0.559_910_7;
    let e = e.clamp(0.0, 1.0);
    if e <= 0.5 { e * e / 3.0 } else { (((e - C) / A).exp() + B) / 12.0 }
}

/// Primaries of the source, for conversion to BT.709
#[derive(Clone, Copy, PartialEq)]
pub enum Primaries {
    Bt709,
    Bt2020,
    DisplayP3,
}

impl Primaries {
    fn to_709(self) -> [[f32; 3]; 3] {
        match self {
            Primaries::Bt709 => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            Primaries::Bt2020 => [[1.6605, -0.5876, -0.0728], [-0.1246, 1.1329, -0.0083], [-0.0182, -0.1006, 1.1187]],
            Primaries::DisplayP3 => [[1.2249, -0.2247, 0.0], [-0.0420, 1.0419, 0.0], [-0.0197, -0.0786, 1.0979]],
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Transfer {
    Pq,
    Hlg,
}

/// HDR10/HLG signal values (0..1, RGBA) to linear BT.709 light, 1.0 = SDR white
pub fn signal_to_linear(signal: &mut [f32], transfer: Transfer, primaries: Primaries) {
    let m = primaries.to_709();
    for px in signal.as_chunks_mut::<4>().0 {
        let mut rgb = [px[0], px[1], px[2]];
        match transfer {
            Transfer::Pq => rgb = rgb.map(pq),
            Transfer::Hlg => {
                // HLG system gamma 1.2 at 1000 nits peak (BT.2100)
                let s = rgb.map(hlg_scene);
                let y = (0.2627 * s[0] + 0.6780 * s[1] + 0.0593 * s[2]).max(1e-9);
                let k = 1000.0 * y.powf(0.2) / REFERENCE_WHITE;
                rgb = s.map(|v| v * k);
            }
        }
        for (i, out) in px[..3].iter_mut().enumerate() {
            *out = m[i][0] * rgb[0] + m[i][1] * rgb[1] + m[i][2] * rgb[2];
        }
    }
}

/// Linear RGBA floats (straight alpha) to premultiplied half floats for the GPU
pub fn to_half(rgba: &[f32]) -> Vec<u16> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = px[3].clamp(0.0, 1.0);
        for &c in &px[..3] {
            let c = if c.is_finite() { c.clamp(-65000.0, 65000.0) } else { 0.0 };
            out.push(half::f16::from_f32(c * a).to_bits());
        }
        out.push(half::f16::from_f32(a).to_bits());
    }
    out
}

// ---- the screen ------------------------------------------------------------------------

/// Whether decoders keep HDR data: the HDR setting is on and the screen is not known to be SDR
pub fn wanted() -> bool {
    crate::settings::current().bool("Hdr") && HEADROOM.get().is_none_or(|h| *h > 1.0)
}

/// How much brighter than SDR white the screen can show (linear; 1 = no HDR). KDE Plasma:
/// the HDR peak brightness divided by the SDR brightness of the output. Read once, in the
/// background; 4 (two stops) until it is known, 1 when no HDR output is found.
pub fn headroom() -> f32 {
    *HEADROOM.get().unwrap_or(&4.0)
}

static HEADROOM: OnceLock<f32> = OnceLock::new();

/// `done` runs when the headroom is known
pub fn read_headroom_in_background(done: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let h = std::env::var("LUMARIS_HDR_HEADROOM").ok().and_then(|v| v.parse().ok()).or_else(kde_headroom).unwrap_or(1.0);
        let _ = HEADROOM.set(h);
        done();
    });
}

/// Whether the window should show HDR: the setting is on and the screen has headroom
pub fn output_wanted() -> bool {
    crate::settings::current().bool("Hdr") && HEADROOM.get().is_some_and(|h| *h > 1.0)
}

fn kde_headroom() -> Option<f32> {
    // the enabled HDR output and its SDR brightness (nits)
    let out = std::process::Command::new("kscreen-doctor").arg("-j").output().ok()?;
    let outputs = json_objects(&String::from_utf8_lossy(&out.stdout));
    let output = outputs.iter().find(|o| o.get("hdr").map(String::as_str) == Some("true") && o.contains_key("sdr-brightness"))?;
    let name = output.get("name")?;
    let sdr: f32 = output.get("sdr-brightness")?.parse().ok()?;
    // the peak brightness KWin uses for that output (set in the display settings)
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")))?;
    let conf = std::fs::read_to_string(cfg.join("kwinoutputconfig.json")).unwrap_or_default();
    let peak = json_objects(&conf)
        .iter()
        .filter(|o| o.get("connectorName") == Some(name))
        .filter(|o| o.get("sdrBrightness").and_then(|v| v.parse::<f32>().ok()) == Some(sdr))
        .find_map(|o| o.get("maxPeakBrightnessOverride")?.parse::<f32>().ok())
        .unwrap_or(1000.0);
    (sdr > 0.0).then(|| (peak / sdr).max(1.0))
}

/// Every JSON object in `text` with its own scalar values (strings unquoted; nested objects and
/// arrays are objects of their own). Enough for reading KDE's settings without a JSON library.
fn json_objects(text: &str) -> Vec<std::collections::HashMap<String, String>> {
    use std::collections::HashMap;
    let mut done = Vec::new();
    let mut stack: Vec<Option<HashMap<String, String>>> = Vec::new(); // None: an array
    let mut key: Option<String> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                stack.push(Some(HashMap::new()));
                key = None;
            }
            '[' => {
                stack.push(None);
                key = None;
            }
            '}' | ']' => {
                if let Some(Some(o)) = stack.pop() {
                    done.push(o);
                }
                key = None;
            }
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            if let Some(e) = chars.next() {
                                s.push(e);
                            }
                        }
                        '"' => break,
                        c => s.push(c),
                    }
                }
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                if chars.peek() == Some(&':') {
                    chars.next();
                    key = Some(s);
                } else if let (Some(k), Some(Some(o))) = (key.take(), stack.last_mut()) {
                    o.insert(k, s);
                }
            }
            c if c.is_ascii_alphanumeric() || c == '-' => {
                let mut s = String::from(c);
                while chars.peek().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')) {
                    s.push(chars.next().unwrap());
                }
                if let (Some(k), Some(Some(o))) = (key.take(), stack.last_mut()) {
                    o.insert(k, s);
                }
            }
            _ => {}
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_functions() {
        // PQ: 10000 nits at 1.0, about 203 nits (SDR white) at 0.58
        assert!((pq(1.0) - 10000.0 / 203.0).abs() < 0.01);
        assert!((pq(0.5807) - 1.0).abs() < 0.02, "{}", pq(0.5807));
        assert_eq!(pq(0.0), 0.0);
        // HLG: 75% signal is about SDR white
        let mut px = [0.75, 0.75, 0.75, 1.0];
        signal_to_linear(&mut px, Transfer::Hlg, Primaries::Bt709);
        assert!((px[0] - 1.0).abs() < 0.1, "{}", px[0]);
        // BT.2020 white stays white
        let mut w = [0.5807, 0.5807, 0.5807, 1.0];
        signal_to_linear(&mut w, Transfer::Pq, Primaries::Bt2020);
        assert!((w[0] - w[1]).abs() < 0.01 && (w[1] - w[2]).abs() < 0.01);
    }

    #[test]
    fn xmp_values() {
        let x = r#"hdrgm:GainMapMax="2.3" hdrgm:Gamma="1" <hdrgm:GainMapMin><rdf:Seq><rdf:li>0.1</rdf:li><rdf:li>0.2</rdf:li><rdf:li>0.3</rdf:li></rdf:Seq></hdrgm:GainMapMin>"#;
        assert_eq!(hdrgm(x, "GainMapMax"), Some([2.3; 3]));
        assert_eq!(hdrgm(x, "GainMapMin"), Some([0.1, 0.2, 0.3]));
        assert_eq!(hdrgm(x, "OffsetSDR"), None);
        let o =
            json_objects(r#"{"outputs": [{"hdr": true, "modes": [{"name": "1920x1080@60"}], "name": "HDMI-A-1", "sdr-brightness": 240}]}"#);
        let out = o.iter().find(|o| o.contains_key("hdr")).unwrap();
        assert_eq!(out["name"], "HDMI-A-1");
        assert_eq!(out["sdr-brightness"], "240");
        assert_eq!(out["hdr"], "true");
    }

    #[test]
    fn weights() {
        let g = GainMap {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
            min: [0.0; 3],
            max: [2.3; 3],
            gamma: [1.0; 3],
            offset_sdr: [0.0; 3],
            offset_hdr: [0.0; 3],
            capacity_min: 0.0,
            capacity_max: 2.3,
        };
        assert_eq!(g.weight(1.0), 0.0);
        assert_eq!(g.weight(8.0), 1.0);
        assert!((g.weight(4.17) - 2.06 / 2.3).abs() < 0.01);
    }
}

#[cfg(test)]
mod screen {
    /// This screen's headroom from KDE (manual check)
    #[test]
    #[ignore]
    fn kde() {
        println!("headroom {:?}", super::kde_headroom());
    }
}
