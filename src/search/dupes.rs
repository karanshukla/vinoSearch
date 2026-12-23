//! Near-duplicate images collapsed into one result: a burst, an edit,
//! a resized or recompressed copy. Byte-identical files already share one
//! result as `copies`; these come back as `similar` on the best-scoring one.
//! Grouped at query time among the hits only, nothing stored, after Orchard
//! Photos' rules (chaseleantj/orchard-photos, `server/groups.py`) with
//! thresholds measured on EmbeddingGemma 2's vision vectors
//! (`bench/near_duplicates.py`).

use crate::index::{Hit, Kind};
use image::{ImageDecoder, ImageReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Cosine to a group's front, its best-scoring image, at which another
/// joins it. The front is fixed: a centre that moved with each member let a
/// borderline photo of another scene in at 0.923, and four more of that
/// scene's copies followed it. On 200 Flickr30k photos, each one's closest
/// other photo scored 0.70 to 0.90; half-size, cropped to 85%, brightened
/// and shifted copies 0.93 to 0.99 to their original. A JPEG saved again at
/// quality 35 scored 0.89 to 0.98, so some of those stay apart. Grouping
/// the 800 bench photos in three random orders made about 375 groups, at
/// most one of them holding two photos.
const ALIKE: f32 = 0.92;
/// The lower bar for a name that differs from a member's only by a size or
/// copy suffix (`-800x400`, ` (1)`, ` copy`) in the same folder: a crop.
/// The middle half of a photo scored 0.81 to 0.98 to the whole.
const ALIKE_NAMED: f32 = 0.80;
/// Screenshots of one app score as copies whatever they show: two windows
/// of a made-up app with different text 0.90 to 0.97, two different apps up
/// to 0.955. So an image with no camera EXIF, the same size as the other,
/// also has to match pixel for pixel: at most this share of a THUMB-square
/// grey thumbnail, brightness and contrast evened out, more than PIXEL_STEP
/// apart. Orchard's 64x64 and 3% can't see text change: different text
/// differed in 0 to 0.6% of pixels. At 256x256, a changed clock differed in
/// at most 0.02%, different text in at least 2.5%; a photo brightened and
/// given more contrast in 0 to 3.7%, half of them under 0.75%. A resized
/// copy or a crop is another size, so its vector alone decides.
const MAX_DIFFERING: f32 = 0.01;
/// On thumbnails spread to a standard deviation of SPREAD grey levels.
const PIXEL_STEP: f32 = 16.0;
const SPREAD: f32 = 48.0;
const THUMB: u32 = 256;

/// What decides a pair without its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    size: (u32, u32),
    /// EXIF names a camera maker or model.
    camera: bool,
}

/// `hits` with each near-duplicate image folded into the best-scoring one
/// of its group, in the order they came. Other kinds pass through.
pub fn collapse(hits: Vec<Hit>) -> Vec<Hit> {
    collapse_with(hits, look, differing)
}

struct Group {
    /// Where its front hit is in the output.
    at: usize,
    front: Vec<f32>,
}

fn collapse_with(
    hits: Vec<Hit>,
    look: impl Fn(&Path) -> Option<Look>,
    differing: impl Fn(&Path, &Path) -> Option<f32>,
) -> Vec<Hit> {
    let mut out: Vec<Hit> = Vec::with_capacity(hits.len());
    let mut groups: Vec<Group> = Vec::new();
    for h in hits {
        let Some(v) = h.vector.as_ref().filter(|_| h.kind == Kind::Image) else {
            out.push(h);
            continue;
        };
        let joins = groups.iter().position(|g| {
            let front = &out[g.at].path;
            let c: f32 = g.front.iter().zip(v).map(|(a, b)| a * b).sum();
            (c >= ALIKE || (c >= ALIKE_NAMED && same_but_suffix(front, &h.path)))
                && pixels_agree(front, &h.path, &look, &differing)
        });
        match joins {
            Some(i) => {
                let front = &mut out[groups[i].at];
                front.similar.push(h.path);
                front.similar.extend(h.copies);
            }
            None => {
                groups.push(Group {
                    at: out.len(),
                    front: v.clone(),
                });
                out.push(h);
            }
        }
    }
    out
}

/// Whether two images alike by their vectors are alike enough: photos with
/// camera EXIF always are, as are images of different sizes (a resized copy,
/// a crop); a screenshot or render the same size as the other must match
/// pixel for pixel. Unreadable counts as alike.
fn pixels_agree(
    a: &str,
    b: &str,
    look: &impl Fn(&Path) -> Option<Look>,
    differing: &impl Fn(&Path, &Path) -> Option<f32>,
) -> bool {
    let (a, b) = (Path::new(a), Path::new(b));
    let (Some(la), Some(lb)) = (look(a), look(b)) else {
        return true;
    };
    if (la.camera && lb.camera) || la.size != lb.size {
        return true;
    }
    differing(a, b).is_none_or(|d| d <= MAX_DIFFERING)
}

/// `a` and `b` in one folder, named alike but for a size or copy suffix:
/// `beach.jpg` and `beach-800x400.jpg`, `beach (1).jpg`, `beach copy.png`.
fn same_but_suffix(a: &str, b: &str) -> bool {
    let (a, b) = (Path::new(a), Path::new(b));
    if a.parent() != b.parent() {
        return false;
    }
    let stem = |p: &Path| base(&p.file_stem().unwrap_or_default().to_string_lossy());
    stem(a) == stem(b)
}

/// A file stem less any trailing size or copy suffixes, lowercased (pinned by
/// `tests::copy_suffixes_come_off_the_name`).
fn base(stem: &str) -> String {
    let mut s = stem.trim().to_lowercase();
    loop {
        let before = s.len();
        for suffix in [" copy", "-copy", "_copy"] {
            if let Some(rest) = s.strip_suffix(suffix) {
                s = rest.trim_end().to_owned();
            }
        }
        if let Some(rest) = without_copy_number(&s) {
            s = rest.to_owned();
        }
        if let Some(rest) = without_size_suffix(&s) {
            s = rest.to_owned();
        }
        if s.len() == before {
            return s;
        }
    }
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

/// `s` less a trailing copy number, `(n)`, and the space before it.
fn without_copy_number(s: &str) -> Option<&str> {
    let inner = s.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    all_digits(&inner[open + 1..]).then(|| s[..open].trim_end())
}

/// `s` less a trailing size suffix: `-800x400`, `_1920x1080`, `-scaled`.
fn without_size_suffix(s: &str) -> Option<&str> {
    let i = s.rfind(['-', '_'])?;
    let tail = &s[i + 1..];
    let dims = tail
        .split_once('x')
        .is_some_and(|(w, h)| all_digits(w) && all_digits(h));
    (dims || tail == "scaled").then(|| &s[..i])
}

/// An image's size and whether its EXIF names a camera, from its header
/// alone. Decoded under indexing's limits: the same files, in the same
/// process.
fn look(path: &Path) -> Option<Look> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(vinosearch_shared::limits::MAX_DECODED_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let size = decoder.dimensions();
    let camera = decoder
        .exif_metadata()
        .ok()
        .flatten()
        .is_some_and(|e| names_camera(&e));
    Some(Look { size, camera })
}

/// Whether EXIF (a TIFF structure, optionally after `Exif\0\0`) has Make
/// (0x010F) or Model (0x0110) in its first IFD.
fn names_camera(exif: &[u8]) -> bool {
    let t = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let le = match t.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return false,
    };
    let u16_at = |i: usize| {
        t.get(i..i + 2).map(|b| {
            let b = [b[0], b[1]];
            if le {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            }
        })
    };
    let u32_at = |i: usize| {
        t.get(i..i + 4).map(|b| {
            let b = [b[0], b[1], b[2], b[3]];
            if le {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            }
        })
    };
    let Some(ifd) = u32_at(4).map(|o| o as usize) else {
        return false;
    };
    let Some(n) = u16_at(ifd) else { return false };
    (0..usize::from(n)).any(|i| matches!(u16_at(ifd + 2 + 12 * i), Some(0x010F | 0x0110)))
}

/// The share of two images' THUMB-square grey thumbnails more than
/// PIXEL_STEP apart; None if either doesn't decode.
fn differing(a: &Path, b: &Path) -> Option<f32> {
    static KEPT: Mutex<Thumbs> = Mutex::new(Thumbs::new());
    let thumb = |p: &Path| {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        Some(evened(&kept.get(p, Stamp::of(p)?, grey_thumb)?))
    };
    let (a, b) = (thumb(a)?, thumb(b)?);
    let apart = a
        .iter()
        .zip(&b)
        .filter(|(x, y)| (*x - *y).abs() > PIXEL_STEP)
        .count();
    Some(apart as f32 / a.len() as f32)
}

/// `path` decoded to a THUMB-square of grey levels.
fn grey_thumb(path: &Path) -> Option<Arc<[u8]>> {
    let bytes = std::fs::read(path).ok()?;
    let rgb = crate::ml::vision::load(&bytes).ok()?;
    let grey = image::DynamicImage::ImageRgb8(rgb).into_luma8();
    let small = image::imageops::resize(&grey, THUMB, THUMB, image::imageops::FilterType::Triangle);
    Some(small.into_raw().into())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stamp {
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Stamp {
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }
}

/// Thumbnails kept in memory: 64 KiB each, room for a few queries' images.
const KEPT_THUMBS: usize = 128;

struct Kept {
    path: PathBuf,
    stamp: Stamp,
    /// None for an image that doesn't decode, so it isn't tried again either.
    thumb: Option<Arc<[u8]>>,
}

/// Thumbnails already drawn, the last used at the end: every keystroke compares
/// much the same images, and decoding one takes tens of milliseconds (pinned by
/// `tests::an_unchanged_image_is_decoded_once`,
/// `tests::a_changed_image_is_decoded_again`,
/// `tests::the_thumbnail_unused_longest_goes_first`).
struct Thumbs(Vec<Kept>);

impl Thumbs {
    const fn new() -> Self {
        Thumbs(Vec::new())
    }

    fn get(
        &mut self,
        path: &Path,
        stamp: Stamp,
        draw: impl FnOnce(&Path) -> Option<Arc<[u8]>>,
    ) -> Option<Arc<[u8]>> {
        let had = self.0.iter().position(|k| k.path == path);
        let kept = match had.map(|i| self.0.remove(i)) {
            Some(k) if k.stamp == stamp => k,
            _ => Kept {
                path: path.to_owned(),
                stamp,
                thumb: draw(path),
            },
        };
        let thumb = kept.thumb.clone();
        if self.0.len() == KEPT_THUMBS {
            self.0.remove(0);
        }
        self.0.push(kept);
        thumb
    }
}

/// `grey` with its brightness and contrast evened out: mean 0, standard
/// deviation SPREAD. An edit that brightens a photo then changes few pixels.
fn evened(grey: &[u8]) -> Vec<f32> {
    let mut grey: Vec<f32> = grey.iter().map(|&p| f32::from(p)).collect();
    let n = grey.len() as f32;
    let mean = grey.iter().sum::<f32>() / n;
    let sd = (grey.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n).sqrt();
    for x in &mut grey {
        *x = (*x - mean) / sd.max(1e-3) * SPREAD;
    }
    grey
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    fn image(path: &str, score: f32, v: &[f32]) -> Hit {
        Hit {
            kind: Kind::Image,
            score,
            path: path.to_owned(),
            line: 0,
            text: String::new(),
            copies: Vec::new(),
            vector: Some(unit(v)),
            similar: Vec::new(),
        }
    }

    const PHOTO: Look = Look {
        size: (4032, 3024),
        camera: true,
    };

    fn photos(hits: Vec<Hit>) -> Vec<(String, Vec<String>)> {
        collapse_with(hits, |_| Some(PHOTO), |_, _| None)
            .into_iter()
            .map(|h| (h.path, h.similar))
            .collect()
    }

    #[test]
    fn a_burst_is_one_result_under_its_best() {
        let got = photos(vec![
            image("/p/a1.jpg", 0.70, &[1.0, 0.0, 0.0]),
            image("/p/cat.jpg", 0.68, &[0.0, 1.0, 0.0]),
            image("/p/a2.jpg", 0.66, &[1.0, 0.05, 0.0]),
            image("/p/a3.jpg", 0.65, &[1.0, 0.0, 0.05]),
        ]);
        assert_eq!(
            got,
            [
                (
                    "/p/a1.jpg".into(),
                    vec!["/p/a2.jpg".into(), "/p/a3.jpg".into()]
                ),
                ("/p/cat.jpg".into(), vec![])
            ]
        );
    }

    #[test]
    fn a_slow_series_does_not_chain() {
        let frames: Vec<Hit> = (0..8)
            .map(|i| {
                let t = i as f32 * 0.12;
                image(&format!("/p/f{i}.jpg"), 0.7, &[t.cos(), t.sin(), 0.0])
            })
            .collect();
        let got = photos(frames);
        assert!(
            got.len() > 1,
            "each frame is close to the last, the last far from the first, and each \
             is held to the first: {got:?}"
        );
    }

    #[test]
    fn a_borderline_member_does_not_drag_its_own_scene_in() {
        let got = photos(vec![
            image("/p/beach.jpg", 0.70, &[1.0, 0.0, 0.0]),
            image("/p/dunes.jpg", 0.69, &[1.0, 0.41, 0.0]), // 0.925 to the beach
            image("/p/dunes (1).jpg", 0.68, &[1.0, 0.55, 0.1]), // 0.87 to the beach
        ]);
        assert_eq!(
            got,
            [
                ("/p/beach.jpg".into(), vec!["/p/dunes.jpg".into()]),
                ("/p/dunes (1).jpg".into(), vec![]),
            ],
            "dunes.jpg is just over the bar to the beach; its other copy is close \
             to it and not to the beach"
        );
    }

    #[test]
    fn a_crop_joins_only_by_a_copy_name_in_the_same_folder() {
        let v = [1.0, 0.0, 0.0];
        let crop = [1.0, 0.55, 0.0]; // cosine 0.876
        let got = photos(vec![
            image("/p/beach.jpg", 0.7, &v),
            image("/p/beach-800x400.jpg", 0.6, &crop),
            image("/q/beach-800x400.jpg", 0.6, &crop),
            image("/p/sunset.jpg", 0.6, &crop),
        ]);
        assert_eq!(
            got,
            [
                ("/p/beach.jpg".into(), vec!["/p/beach-800x400.jpg".into()]),
                ("/q/beach-800x400.jpg".into(), vec!["/p/sunset.jpg".into()]),
            ]
        );
    }

    fn two_shots() -> Vec<Hit> {
        vec![
            image("/s/a.png", 0.7, &[1.0, 0.0]),
            image("/s/b.png", 0.69, &[1.0, 0.01]),
        ]
    }

    /// The results for `a.png` (1280x800) and `b.png` (`b_size`), with
    /// pixels that differ by 0.5.
    fn shots_with_b_sized(b_size: (u32, u32)) -> usize {
        let look = move |p: &Path| {
            Some(Look {
                size: if p.ends_with("a.png") {
                    (1280, 800)
                } else {
                    b_size
                },
                camera: false,
            })
        };
        collapse_with(two_shots(), look, |_, _| Some(0.5)).len()
    }

    #[test]
    fn screenshots_must_match_pixel_for_pixel() {
        let shot = Look {
            size: (1280, 800),
            camera: false,
        };
        let n = |d: f32| collapse_with(two_shots(), |_| Some(shot), move |_, _| Some(d)).len();
        assert_eq!(n(0.02), 2);
        assert_eq!(n(0.001), 1);
    }

    #[test]
    fn screenshots_of_different_shapes_are_left_to_the_vectors() {
        assert_eq!(shots_with_b_sized((800, 800)), 1);
    }

    #[test]
    fn a_screenshot_at_half_the_size_is_a_resized_copy_left_to_the_vectors() {
        assert_eq!(shots_with_b_sized((640, 400)), 1);
    }

    /// Through real files: a brightened copy matches, a changed panel doesn't.
    #[test]
    fn an_edit_matches_pixel_for_pixel_and_new_content_does_not() {
        let dir = std::env::temp_dir().join(format!("vinosearch-dupes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let draw = |name: &str, lift: u8, panel: bool| {
            let img = image::RgbImage::from_fn(640, 400, |x, y| {
                let mut v = ((x / 4 + y / 3) % 200) as u8;
                if panel && (300..420).contains(&x) && (100..220).contains(&y) {
                    v = 250;
                }
                let v = v.saturating_add(lift);
                image::Rgb([v, v, v])
            });
            let path = dir.join(name);
            img.save(&path).unwrap();
            path
        };
        let base = draw("base.png", 0, false);
        let brighter = draw("brighter.png", 30, false);
        let changed = draw("changed.png", 0, true);
        assert!(differing(&base, &brighter).unwrap() <= MAX_DIFFERING);
        assert!(differing(&base, &changed).unwrap() > MAX_DIFFERING);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn stamp(len: u64) -> Stamp {
        Stamp {
            modified: SystemTime::UNIX_EPOCH,
            len,
        }
    }

    /// Whether asking for `path` drew it, rather than finding it kept.
    fn draws(thumbs: &mut Thumbs, path: &str, stamp: Stamp) -> bool {
        let mut drew = false;
        thumbs.get(Path::new(path), stamp, |_| {
            drew = true;
            None
        });
        drew
    }

    #[test]
    fn an_unchanged_image_is_decoded_once() {
        let mut thumbs = Thumbs::new();
        assert!(draws(&mut thumbs, "/a.png", stamp(1)));
        assert!(!draws(&mut thumbs, "/a.png", stamp(1)));
    }

    #[test]
    fn a_changed_image_is_decoded_again() {
        let mut thumbs = Thumbs::new();
        assert!(draws(&mut thumbs, "/a.png", stamp(1)));
        assert!(draws(&mut thumbs, "/a.png", stamp(2)));
        assert!(!draws(&mut thumbs, "/a.png", stamp(2)));
    }

    #[test]
    fn the_thumbnail_unused_longest_goes_first() {
        let mut thumbs = Thumbs::new();
        for i in 0..KEPT_THUMBS {
            draws(&mut thumbs, &format!("/{i}.png"), stamp(1));
        }
        assert!(!draws(&mut thumbs, "/0.png", stamp(1)));
        assert!(draws(&mut thumbs, "/one more.png", stamp(1)));
        assert_eq!(thumbs.0.len(), KEPT_THUMBS);
        assert!(!draws(&mut thumbs, "/0.png", stamp(1)), "just used");
        assert!(draws(&mut thumbs, "/1.png", stamp(1)));
    }

    #[test]
    fn other_kinds_and_copies_pass_through() {
        let mut a = image("/p/a.jpg", 0.7, &[1.0, 0.0]);
        let mut b = image("/p/b.jpg", 0.6, &[1.0, 0.0]);
        b.copies = vec!["/backup/b.jpg".into()];
        let mut text = image("/n.md", 0.8, &[1.0, 0.0]);
        text.kind = Kind::Text;
        a.copies = vec!["/backup/a.jpg".into()];
        let got = collapse_with(vec![text, a, b], |_| Some(PHOTO), |_, _| None);
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].copies, ["/backup/a.jpg"]);
        assert_eq!(got[1].similar, ["/p/b.jpg", "/backup/b.jpg"]);
    }

    #[test]
    fn copy_suffixes_come_off_the_name() {
        for (a, b) in [
            ("beach", "beach-800x400"),
            ("beach", "Beach (1)"),
            ("beach", "beach copy"),
            ("beach", "beach copy (2)"),
            ("IMG_2041", "IMG_2041_1920x1080"),
            ("photo", "photo-scaled"),
        ] {
            assert_eq!(base(a), base(b), "{a} / {b}");
        }
        assert_ne!(base("beach"), base("beach2"));
        assert_ne!(base("IMG_2041"), base("IMG_2042"));
        assert_ne!(base("plan (draft)"), base("plan"));
    }

    #[test]
    fn exif_naming_a_camera() {
        let little_endian_make_only =
            b"Exif\0\0II*\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x06\0\0\0\x1a\0\0\0";
        assert!(names_camera(little_endian_make_only));
        let orientation_only = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        assert!(!names_camera(orientation_only));
        assert!(!names_camera(b"Exif\0\0junk"));
        assert!(!names_camera(b"II*\0\xff\xff\0\0"));
    }
}
