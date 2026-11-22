//! `fleet bundles push`: the local checks of an upload, the multipart body and the command.
//!
//! Everything about the files is checked before the first connection: the image name, a stray
//! `.sig`, the size caps. An error names a path the operator typed, never file contents. Paths
//! are shown escaped and capped, since a file name can carry control characters.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;

use super::BUNDLES_PATH;
use crate::fleet::text::cell;
use crate::fleet::view::{Fields, parse_json};
use crate::fleet::{Access, FleetError, Method, Request, encode_path_segment, valid_controller_id};

/// Appended to the image path, in the order they are sent after the image.
const SIDECAR_SUFFIXES: [&str; 3] = [".sha256", ".version", ".chip"];
const IMAGE_SUFFIX: &str = ".bin";
const SIG_SUFFIX: &str = ".sig";
/// The boundary is this plus a counter, re-chosen until it is not in the payload.
const BOUNDARY_PREFIX: &str = "rf-boundary-";
/// The server's upload cap for the image.
const IMAGE_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The server's cap for each sidecar.
const SIDECAR_MAX_BYTES: u64 = 128;
/// The server's cap for the bundle name (the image file name without `.bin`).
const NAME_MAX: usize = 64;
/// An upload of 8 MiB over a slow tunnel: connect, send and answer together.
const PUSH_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest path or server text shown in a message, in characters.
const SHOWN_MAX: usize = 200;
/// What to do when the answer to the upload never came.
const LOST_HINT: &str =
    "the push may still have completed: list the bundles (`fleet bundles`) before retrying";

pub struct PushArgs {
    pub image: PathBuf,
    /// `Some(id)` for `--target`, `None` for `--generic`.
    pub target: Option<String>,
    pub mgmt_url: Option<String>,
}

/// One file of the form: its name on the wire and its bytes.
#[derive(Debug, PartialEq, Eq)]
struct Part {
    file_name: String,
    bytes: Vec<u8>,
}

fn shown(path: &Path) -> String {
    cell(&path.to_string_lossy(), SHOWN_MAX)
}

/// The `<name>` of `<name>.bin`, if it is one the server accepts.
fn check_image_file_name(file_name: &str) -> Result<&str, String> {
    let name = file_name
        .strip_suffix(IMAGE_SUFFIX)
        .ok_or_else(|| format!("the image file name must end in {IMAGE_SUFFIX}"))?;
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(format!(
            "bad bundle name: it must be 1 to {NAME_MAX} characters long"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(
            "bad bundle name: only letters, digits, '.', '_' and '-' are allowed".to_string(),
        );
    }
    if name.starts_with(['.', '-']) {
        return Err("bad bundle name: it must not start with '.' or '-'".to_string());
    }
    if name.contains("..") {
        return Err("bad bundle name: it must not contain '..'".to_string());
    }
    Ok(name)
}

/// At most `max` bytes of the file; one more byte is an error naming the file.
fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(max + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("cannot read {}: {}", shown(path), e.kind()))?;
    if bytes.len() as u64 > max {
        return Err(format!("{} is larger than {max} bytes", shown(path)));
    }
    Ok(bytes)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The image and its three sidecars, checked: the four parts in send order.
fn load(image: &Path) -> Result<Vec<Part>, String> {
    let file_name = image
        .file_name()
        .ok_or_else(|| format!("the image file name must end in {IMAGE_SUFFIX}"))?
        .to_str()
        .ok_or("bad bundle name: the file name is not UTF-8 text")?;
    check_image_file_name(file_name)?;
    // A signature is checked first and without following a symlink: a dangling one counts.
    let sig = with_suffix(image, SIG_SUFFIX);
    match fs::symlink_metadata(&sig) {
        Ok(_) => {
            return Err(format!(
                "{} exists: a signed bundle is not accepted here; remove the signature file or push the unsigned bundle",
                shown(&sig)
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {}: {}", shown(&sig), e.kind())),
    }
    let bytes = read_capped(image, IMAGE_MAX_BYTES)?;
    if bytes.is_empty() {
        return Err(format!("{} is empty", shown(image)));
    }
    let mut parts = vec![Part {
        file_name: file_name.to_string(),
        bytes,
    }];
    for suffix in SIDECAR_SUFFIXES {
        parts.push(Part {
            file_name: format!("{file_name}{suffix}"),
            bytes: read_capped(&with_suffix(image, suffix), SIDECAR_MAX_BYTES)?,
        });
    }
    Ok(parts)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Whether a part's bytes would be read as a delimiter: `\r\n--<boundary>`, also directly after
/// the blank line that ends the part's header.
fn clashes(bytes: &[u8], delimiter: &[u8]) -> bool {
    bytes.starts_with(&delimiter[2..]) || find(bytes, delimiter).is_some()
}

/// The `multipart/form-data` body of `parts`, each as `name="file"`, and its boundary: the first
/// of `<prefix>0`, `<prefix>1`, ... that no part contains.
fn multipart(parts: &[Part]) -> (String, Vec<u8>) {
    let mut n = 0u64;
    let boundary = loop {
        let candidate = format!("{BOUNDARY_PREFIX}{n}");
        let delimiter = format!("\r\n--{candidate}");
        if !parts
            .iter()
            .any(|p| clashes(&p.bytes, delimiter.as_bytes()))
        {
            break candidate;
        }
        n += 1;
    };
    let mut body = Vec::with_capacity(parts.iter().map(|p| p.bytes.len() + 256).sum());
    for part in parts {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\n\r\n",
                part.file_name
            )
            .as_bytes(),
        );
        body.extend_from_slice(&part.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

fn push_path(target: Option<&str>) -> String {
    match target {
        Some(id) => format!("{BUNDLES_PATH}?target={id}"),
        None => format!("{BUNDLES_PATH}?generic=true"),
    }
}

/// Uploads the bundle at `args.image`. The file checks run before the connection and before any
/// prompt; a bundle bound to a device is refused before the upload unless that device is
/// enrolled, since a mistyped id would bind it to nobody for good.
pub fn push(args: PushArgs) -> anyhow::Result<ExitCode> {
    if let Some(id) = &args.target {
        anyhow::ensure!(
            valid_controller_id(id),
            "--target is not a valid controller id"
        );
    }
    let access = Access::resolve(args.mgmt_url.as_deref())?;
    let parts = load(&args.image).map_err(anyhow::Error::msg)?;
    let client = access.connect()?;

    if let Some(id) = &args.target {
        let path = format!("/rest/v1/targets/{}", encode_path_segment(id));
        match client.get(&path)? {
            (200, _) => {}
            (404, _) => {
                return Err(FleetError::Request(format!(
                    "no enrolled device {id}: check the id, enrol it with `fleet targets create {id}`, or push it with --generic"
                ))
                .into());
            }
            (status, _) => {
                client.check_status(&path, status)?;
                return Err(FleetError::Request(format!(
                    "unexpected HTTP {status} from GET {path}"
                ))
                .into());
            }
        }
    }

    let (boundary, body) = multipart(&parts);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let path = push_path(args.target.as_deref());
    let answer = client.send(
        &Request::write(Method::Post, &path, LOST_HINT)
            .with_body(&content_type, &body)
            .success(201)
            .timeout(PUSH_TIMEOUT),
    )?;
    let line = module_line(&answer, args.target.as_deref()).map_err(|why| FleetError::Lost {
        what: format!("POST {path}"),
        reason: why,
        hint: LOST_HINT.to_string(),
        answered: true,
    })?;
    let mut out = std::io::stdout().lock();
    out.write_all(line.as_bytes())
        .and_then(|()| out.flush())
        .context(crate::fleet::StdoutWrite(
            "the bundle was uploaded, but the result could not be written to stdout",
        ))?;
    Ok(ExitCode::SUCCESS)
}

/// The one result line from the server's 201 answer, its strings escaped; the error is why the
/// answer is not a software module.
fn module_line(answer: &str, target: Option<&str>) -> Result<String, String> {
    const NOT_A_MODULE: &str = "the 201 answer carries no software module id, name and version";
    let value = parse_json(answer).map_err(|_| NOT_A_MODULE.to_string())?;
    let f = Fields::of(&value, "the answer").map_err(|_| NOT_A_MODULE.to_string())?;
    let (Ok(id), Ok(name), Ok(version)) = (f.u64("id"), f.str("name"), f.str("version")) else {
        return Err(NOT_A_MODULE.to_string());
    };
    let bound = match target {
        None => "generic".to_string(),
        Some(device) => format!("bound to {device}"),
    };
    Ok(format!(
        "uploaded bundle: id {id}, name {}, version {}, {bound}\n",
        cell(name, SHOWN_MAX),
        cell(version, SHOWN_MAX)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, bytes: &[u8]) -> Part {
        Part {
            file_name: name.to_owned(),
            bytes: bytes.to_vec(),
        }
    }

    /// A complete bundle named `name` in `dir`.
    fn bundle(dir: &Path, name: &str) -> PathBuf {
        let image = dir.join(format!("{name}.bin"));
        fs::write(&image, b"IMAGE").expect("image");
        for (suffix, text) in [
            (".sha256", "abc123\n"),
            (".version", "1.2.3\n"),
            (".chip", "esp32c6\n"),
        ] {
            fs::write(with_suffix(&image, suffix), text).expect("sidecar");
        }
        image
    }

    #[test]
    fn the_paths_are_built_from_the_wire_names() {
        assert_eq!(
            push_path(Some("dev-a1")),
            "/rest/v1/fleet/bundles?target=dev-a1"
        );
        assert_eq!(push_path(None), "/rest/v1/fleet/bundles?generic=true");
    }

    #[test]
    fn image_file_names_follow_the_server_rule() {
        assert_eq!(check_image_file_name("clock-1.2.bin"), Ok("clock-1.2"));
        assert_eq!(check_image_file_name("a.bin.bin"), Ok("a.bin"));
        assert!(check_image_file_name("clock").is_err());
        assert!(check_image_file_name("clock.bin.sig").is_err());
        let long = format!("{}.bin", "a".repeat(65));
        let longest = format!("{}.bin", "a".repeat(64));
        assert!(
            check_image_file_name(&long)
                .unwrap_err()
                .contains("1 to 64 ")
        );
        assert!(
            check_image_file_name(".bin")
                .unwrap_err()
                .contains("1 to 64")
        );
        assert!(check_image_file_name(&longest).is_ok());
        for bad in [
            ".hidden.bin",
            "-x.bin",
            "a..b.bin",
            "a b.bin",
            "a/b.bin",
            "a\u{e9}.bin",
            "a\nb.bin",
            "a\"b.bin",
        ] {
            assert!(
                check_image_file_name(bad)
                    .unwrap_err()
                    .starts_with("bad bundle name"),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_complete_bundle_loads_in_send_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = bundle(dir.path(), "clock-1.2");
        let parts = load(&image).expect("a bundle");
        let names: Vec<&str> = parts.iter().map(|p| p.file_name.as_str()).collect();
        assert_eq!(
            names,
            [
                "clock-1.2.bin",
                "clock-1.2.bin.sha256",
                "clock-1.2.bin.version",
                "clock-1.2.bin.chip"
            ]
        );
        assert_eq!(parts[0].bytes, b"IMAGE");
        assert_eq!(parts[3].bytes, b"esp32c6\n");
    }

    /// What `fleet bundle` writes loads in `push`: the same writer, read back.
    #[test]
    fn what_the_bundle_writer_writes_loads_in_push() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = dir.path().join("idf_c3_watchtower_spiel-v1.2.3.bin");
        let bytes = [&[0xE9u8][..], &[7u8; 40]].concat();
        fs::write(&image, &bytes).expect("image");
        let sha = crate::bundle::sha256_hex(&bytes);
        crate::bundle::write_sidecars(&image, &sha, "1.2.3", "esp32c3").expect("sidecars");
        let parts = load(&image).expect("the writer's output loads");
        assert_eq!(parts[0].bytes, bytes);
        assert_eq!(parts[1].bytes, format!("{sha}\n").into_bytes());
        assert_eq!(parts[2].bytes, b"1.2.3\n");
        assert_eq!(parts[3].bytes, b"esp32c3\n");
        // The writer never writes a signature, so nothing blocks the push.
        assert!(!with_suffix(&image, SIG_SUFFIX).exists());
    }

    #[test]
    fn local_refusals_happen_before_any_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path();
        assert!(
            load(&d.join("a b.bin"))
                .unwrap_err()
                .starts_with("bad bundle name")
        );
        assert_eq!(
            load(&d.join("clock.img")).unwrap_err(),
            "the image file name must end in .bin"
        );
        let e = load(&d.join("none.bin")).unwrap_err();
        assert!(
            e.starts_with("cannot read ") && e.contains("none.bin"),
            "{e}"
        );
        let image = bundle(d, "ok-1");
        fs::remove_file(d.join("ok-1.bin.chip")).expect("remove");
        let e = load(&image).unwrap_err();
        assert!(e.contains("ok-1.bin.chip"), "{e}");
        let image = bundle(d, "signed-1");
        fs::write(d.join("signed-1.bin.sig"), b"sig").expect("sig");
        let e = load(&image).unwrap_err();
        assert!(
            e.contains("signed-1.bin.sig exists: a signed bundle"),
            "{e}"
        );
        let image = bundle(d, "empty-1");
        fs::write(&image, b"").expect("empty");
        assert!(load(&image).unwrap_err().ends_with("is empty"));
        let image = bundle(d, "big-1");
        let max = usize::try_from(IMAGE_MAX_BYTES).expect("fits");
        fs::write(&image, vec![1u8; max]).expect("at the cap");
        assert!(load(&image).is_ok());
        fs::write(&image, vec![1u8; max + 1]).expect("over the cap");
        assert!(
            load(&image)
                .unwrap_err()
                .contains("is larger than 8388608 bytes")
        );
        for suffix in SIDECAR_SUFFIXES {
            let image = bundle(d, "side-1");
            let sidecar = d.join(format!("side-1.bin{suffix}"));
            fs::write(&sidecar, vec![b'a'; 128]).expect("at the cap");
            assert!(load(&image).is_ok(), "{suffix}");
            fs::write(&sidecar, vec![b'a'; 129]).expect("over the cap");
            let e = load(&image).unwrap_err();
            assert!(
                e.contains(suffix) && e.ends_with("is larger than 128 bytes"),
                "{e}"
            );
        }
        fs::create_dir(d.join("dir-1.bin")).expect("dir");
        assert!(
            load(&d.join("dir-1.bin"))
                .unwrap_err()
                .starts_with("cannot read ")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_signature_symlink_still_refuses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = bundle(dir.path(), "sym-1");
        std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join("sym-1.bin.sig"))
            .expect("symlink");
        let e = load(&image).unwrap_err();
        assert!(e.contains("a signed bundle is not accepted"), "{e}");
    }

    #[test]
    fn errors_name_the_path_and_never_the_contents() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = bundle(dir.path(), "leak-1");
        fs::write(dir.path().join("leak-1.bin.sha256"), vec![b'S'; 500]).expect("sidecar");
        let e = load(&image).unwrap_err();
        assert!(
            e.contains("leak-1.bin.sha256") && !e.contains("SSSS"),
            "{e}"
        );
        let shown = shown(Path::new("a\u{1b}[2J.bin"));
        assert!(!shown.contains('\u{1b}'), "{shown}");
    }

    #[test]
    fn the_multipart_body_is_exact_for_a_small_bundle() {
        let parts = [
            part("x-1.bin", b"IMG"),
            part("x-1.bin.sha256", b"ab\n"),
            part("x-1.bin.version", b"1.0\n"),
            part("x-1.bin.chip", b"esp32c6\n"),
        ];
        let (boundary, body) = multipart(&parts);
        assert_eq!(boundary, "rf-boundary-0");
        let expected = "\
--rf-boundary-0\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"x-1.bin\"\r\n\r\n\
IMG\r\n\
--rf-boundary-0\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"x-1.bin.sha256\"\r\n\r\n\
ab\n\r\n\
--rf-boundary-0\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"x-1.bin.version\"\r\n\r\n\
1.0\n\r\n\
--rf-boundary-0\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"x-1.bin.chip\"\r\n\r\n\
esp32c6\n\r\n\
--rf-boundary-0--\r\n";
        assert_eq!(String::from_utf8(body).expect("ASCII"), expected);
    }

    #[test]
    fn a_boundary_found_in_the_payload_is_replaced() {
        let parts = [
            part("x-1.bin", b"head\r\n--rf-boundary-0\r\ntail"),
            part("x-1.bin.sha256", b"--rf-boundary-1 and more"),
            part("x-1.bin.version", b"1.0"),
            part("x-1.bin.chip", b"esp32c6"),
        ];
        let (boundary, body) = multipart(&parts);
        assert_eq!(boundary, "rf-boundary-2");
        let delimiter = format!("\r\n--{boundary}");
        let mut count = 0;
        let mut at = 0;
        while let Some(pos) = find(&body[at..], delimiter.as_bytes()) {
            count += 1;
            at += pos + delimiter.len();
        }
        assert_eq!(
            count, 4,
            "three part delimiters after the first, plus the close"
        );
        assert!(body.starts_with(format!("--{boundary}\r\n").as_bytes()));
        assert!(body.ends_with(format!("\r\n--{boundary}--\r\n").as_bytes()));
        let (b, _) = multipart(&[part("a", b"--rf-boundary-0"), part("b", b"")]);
        assert_eq!(b, "rf-boundary-1");
        let (b, _) = multipart(&[part("a", b"x--rf-boundary-0\r\n")]);
        assert_eq!(b, "rf-boundary-0");
    }

    #[test]
    fn the_result_line_escapes_the_servers_strings() {
        let line = module_line(
            r#"{"id":77,"name":"clock-1.2","version":"1.2\u001b[2J.0"}"#,
            Some("dev-a1"),
        )
        .expect("line");
        assert_eq!(
            line,
            "uploaded bundle: id 77, name clock-1.2, version 1.2\\u{1b}[2J.0, bound to dev-a1\n"
        );
        assert!(module_line(r#"{"id":1,"name":"a"}"#, None).is_err());
        assert!(module_line("<html>", None).is_err());
    }
}
