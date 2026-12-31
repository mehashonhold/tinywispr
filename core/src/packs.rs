//! Model catalog, pack selection, verified HTTPS downloads with resume, unpacking, and removal (section 6.7).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const CATALOG_JSON: &str = include_str!("../data/catalog.json");

/// The English pack shipped inside the installer (`en-ru-uk.tzf.gz`).
pub const INCLUDED_PACK: &str = "en-ru-uk";

/// Maximum allowed decompressed size of any single model file (100 MB).
pub const MAX_UNPACK_BYTES: u64 = 100 * 1024 * 1024;

/// Minimum interval between progress callbacks (at most 10/s).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Default retry backoff intervals (1 s, 3 s, 9 s).
pub const DEFAULT_RETRY_WAITS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(9),
];

#[derive(Clone, Debug, Deserialize)]
pub struct BaseFile {
    pub file: String,
    pub gz_bytes: u64,
    pub gz_sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PackInfo {
    pub file: String,
    pub gz_bytes: u64,
    pub gz_sha256: String,
    pub langs: Vec<String>,
}

impl PackInfo {
    /// Pack identifier without `.tzf` suffix (e.g. `"en-ru-uk"`).
    pub fn id(&self) -> &str {
        self.file.strip_suffix(".tzf").unwrap_or(&self.file)
    }

    /// Approximate download size in whole megabytes for UI labels.
    pub fn mb(&self) -> u32 {
        self.gz_bytes.saturating_add(500_000).div_euclid(1_000_000) as u32
    }

    pub fn as_spec(&self) -> FileSpec {
        FileSpec {
            file: self.file.clone(),
            gz_bytes: self.gz_bytes,
            gz_sha256: self.gz_sha256.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct LangInfo {
    pub code: String,
    pub name: String,
    pub native: String,
}

/// Common descriptor for any downloadable/verifiable `.gz` model file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSpec {
    pub file: String,
    pub gz_bytes: u64,
    pub gz_sha256: String,
}

impl BaseFile {
    pub fn as_spec(&self) -> FileSpec {
        FileSpec {
            file: self.file.clone(),
            gz_bytes: self.gz_bytes,
            gz_sha256: self.gz_sha256.clone(),
        }
    }
}

/// Parsed `core/data/catalog.json`.
#[derive(Clone, Debug, Deserialize)]
pub struct Catalog {
    pub revision: String,
    pub url: String,
    pub base: Vec<BaseFile>,
    pub packs: Vec<PackInfo>,
    pub langs: Vec<LangInfo>,
    pub prefer: HashMap<String, Vec<String>>,
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();

/// Access the embedded model catalog.
pub fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| {
        serde_json::from_str(CATALOG_JSON).unwrap_or_else(|_| Catalog {
            revision: String::new(),
            url: String::new(),
            base: Vec::new(),
            packs: Vec::new(),
            langs: Vec::new(),
            prefer: HashMap::new(),
        })
    })
}

impl Catalog {
    /// Download URL for `file` (e.g. `"en-ru-uk.tzf"` -> `".../en-ru-uk.tzf.gz"`).
    pub fn url_for(&self, file: &str) -> String {
        self.url
            .replace("{revision}", &self.revision)
            .replace("{file}", file)
    }

    /// The 4 files included in the installer (`silero_vad.onnx`, `tinylid.bin`, `tinypar.tpar`, `en-ru-uk.tzf`).
    pub fn included_files(&self) -> Vec<FileSpec> {
        let mut out: Vec<FileSpec> = self.base.iter().map(BaseFile::as_spec).collect();
        if let Some(en) = self.pack(INCLUDED_PACK) {
            out.push(en.as_spec());
        }
        out
    }

    /// Look up a pack by id (`"en-ru-uk"`) or file name (`"en-ru-uk.tzf"`).
    pub fn pack(&self, id_or_file: &str) -> Option<&PackInfo> {
        self.packs
            .iter()
            .find(|p| p.id() == id_or_file || p.file == id_or_file)
    }

    /// Look up language display metadata by code.
    pub fn lang(&self, code: &str) -> Option<&LangInfo> {
        self.langs
            .iter()
            .find(|l| l.code.eq_ignore_ascii_case(code))
    }

    /// True if `pack_id` is completely unpacked and passes magic-header validation in `models_dir`.
    pub fn is_pack_installed(&self, models_dir: &Path, pack_id: &str) -> bool {
        let Some(pack) = self.pack(pack_id) else {
            return false;
        };
        is_valid_unpacked_file(&models_dir.join(&pack.file))
    }

    /// True if required base models (`silero_vad.onnx` and `tinylid.bin`) are installed.
    pub fn is_base_installed(&self, models_dir: &Path) -> bool {
        is_valid_unpacked_file(&models_dir.join("silero_vad.onnx"))
            && is_valid_unpacked_file(&models_dir.join("tinylid.bin"))
    }

    /// All currently installed packs.
    pub fn installed_packs(&self, models_dir: &Path) -> Vec<&PackInfo> {
        self.packs
            .iter()
            .filter(|p| is_valid_unpacked_file(&models_dir.join(&p.file)))
            .collect()
    }

    /// Pick the installed pack to use for `lang`:
    /// first installed in `prefer[lang]`, else the installed pack with the fewest languages containing it.
    pub fn pack_for(&self, models_dir: &Path, lang: &str) -> Option<&PackInfo> {
        let key = lang.to_ascii_lowercase();
        if let Some(pref) = self.prefer.get(&key) {
            for pack_id in pref {
                if let Some(p) = self.pack(pack_id)
                    && is_valid_unpacked_file(&models_dir.join(&p.file))
                {
                    return Some(p);
                }
            }
        }
        self.packs
            .iter()
            .filter(|p| {
                p.langs.iter().any(|l| l.eq_ignore_ascii_case(lang))
                    && is_valid_unpacked_file(&models_dir.join(&p.file))
            })
            .min_by(|a, b| {
                a.langs
                    .len()
                    .cmp(&b.langs.len())
                    .then_with(|| a.id().cmp(b.id()))
            })
    }

    /// Pick the best pack to download for `lang` when it is not yet installed.
    pub fn pack_to_download(&self, lang: &str) -> Option<&PackInfo> {
        let key = lang.to_ascii_lowercase();
        if let Some(pref) = self.prefer.get(&key) {
            for pack_id in pref {
                if let Some(p) = self.pack(pack_id) {
                    return Some(p);
                }
            }
        }
        self.packs
            .iter()
            .filter(|p| p.langs.iter().any(|l| l.eq_ignore_ascii_case(lang)))
            .min_by(|a, b| {
                a.langs
                    .len()
                    .cmp(&b.langs.len())
                    .then_with(|| a.id().cmp(b.id()))
            })
    }

    /// Pure suggestion logic: keyboard layout language tags that TinyASR supports and that are not yet installed.
    pub fn suggested_from_codes(&self, models_dir: &Path, layout_tags: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for tag in layout_tags {
            let base = normalize_layout_tag(tag);
            let Some(info) = self.lang(&base) else {
                continue;
            };
            if self.pack_for(models_dir, &info.code).is_some() {
                continue;
            }
            if !out.contains(&info.code) {
                out.push(info.code.clone());
            }
        }
        out
    }

    /// Suggested languages derived from the system's installed keyboard layouts (Windows).
    pub fn suggested(&self, models_dir: &Path) -> Vec<String> {
        let layouts = system_keyboard_langs();
        self.suggested_from_codes(models_dir, &layouts)
    }
}

fn normalize_layout_tag(tag: &str) -> String {
    let lower = tag.trim().to_ascii_lowercase();
    if lower.starts_with("yue") || lower == "zh-hk" || lower == "zh-mo" {
        return "yue".into();
    }
    let base = lower.split(['-', '_']).next().unwrap_or("");
    // Legacy ISO 639-1 aliases.
    match base {
        "iw" => "he".into(),
        "in" => "id".into(),
        "nb" | "nn" => "no".into(),
        other => other.to_string(),
    }
}

/// Basic integrity check for an unpacked model file on disk (no sidecar required).
pub fn is_valid_unpacked_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() < 16 {
        return false;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some("tzf") => &magic[..3] == b"TZF",
        Some("bin") => &magic == b"TLID",
        Some("tpar") => &magic == b"TPAR",
        Some("onnx") => meta.len() > 1024,
        _ => true,
    }
}

/// Download progress states matching section 9.1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DownloadState {
    #[default]
    Running,
    Waiting,
    Done,
    Failed,
    Cancelled,
}

/// Progress update emitted at most 10 times per second during downloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    pub pack: String,
    pub done: u64,
    pub total: u64,
    pub state: DownloadState,
    pub message: Option<String>,
}

/// Download configuration (production defaults enforce HTTPS, 3x disk check, and 1/3/9 s retries).
#[derive(Clone, Debug)]
pub struct DownloadOptions {
    pub https_only: bool,
    pub retry_waits: [Duration; 3],
    pub check_disk_space: bool,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            https_only: true,
            retry_waits: DEFAULT_RETRY_WAITS,
            check_disk_space: true,
        }
    }
}

/// Structured error from pack download or verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadError {
    Cancelled,
    InsufficientSpace { needed: u64, available: u64 },
    HashMismatch { expected: String, actual: String },
    SizeMismatch { expected: u64, actual: u64 },
    UnpackLimitExceeded,
    Network(String),
    Io(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "Download cancelled."),
            Self::InsufficientSpace { needed, available } => write!(
                f,
                "Not enough free disk space (need {} MB, {} MB available).",
                needed / 1_000_000 + 1,
                available / 1_000_000
            ),
            Self::HashMismatch { .. } => {
                write!(f, "Downloaded file failed verification. Please try again.")
            }
            Self::SizeMismatch { expected, actual } => write!(
                f,
                "Downloaded file size did not match ({actual} vs {expected} bytes)."
            ),
            Self::UnpackLimitExceeded => {
                write!(f, "Unpacked model exceeded the 100 MB safety limit.")
            }
            Self::Network(msg) => write!(f, "{msg}"),
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Compute the lowercase hex SHA-256 and byte length of a file on disk.
pub fn sha256_file(path: &Path) -> Result<(u64, String), DownloadError> {
    let f =
        File::open(path).map_err(|e| DownloadError::Io(format!("open {}: {e}", path.display())))?;
    let mut reader = BufReader::new(f);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| DownloadError::Io(format!("read {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((total, hex))
}

/// Verify that a `.gz` file matches the expected size and SHA-256 in `spec`.
pub fn verify_gz_file(path: &Path, spec: &FileSpec) -> Result<(), DownloadError> {
    let (size, actual) = sha256_file(path)?;
    if size != spec.gz_bytes {
        return Err(DownloadError::SizeMismatch {
            expected: spec.gz_bytes,
            actual: size,
        });
    }
    if !actual.eq_ignore_ascii_case(&spec.gz_sha256) {
        return Err(DownloadError::HashMismatch {
            expected: spec.gz_sha256.clone(),
            actual,
        });
    }
    Ok(())
}

/// Verify a `.gz` file against `spec`, then unpack it atomically into `dest_path` with a 100 MB cap.
pub fn verify_and_unpack_gz(
    gz_path: &Path,
    spec: &FileSpec,
    dest_path: &Path,
) -> Result<(), DownloadError> {
    verify_gz_file(gz_path, spec)?;

    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| DownloadError::Io(format!("mkdir {}: {e}", parent.display())))?;
    }

    let mut tmp_name = dest_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    tmp_name.push(".tmp");
    let tmp_path = dest_path.with_file_name(tmp_name);

    let unpack_res = (|| -> Result<(), DownloadError> {
        let src = File::open(gz_path)
            .map_err(|e| DownloadError::Io(format!("open {}: {e}", gz_path.display())))?;
        let mut decoder = GzDecoder::new(BufReader::new(src));
        let dst = File::create(&tmp_path)
            .map_err(|e| DownloadError::Io(format!("create {}: {e}", tmp_path.display())))?;
        let mut writer = BufWriter::new(dst);
        let mut buf = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            let n = decoder
                .read(&mut buf)
                .map_err(|e| DownloadError::Io(format!("gunzip {}: {e}", gz_path.display())))?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > MAX_UNPACK_BYTES {
                return Err(DownloadError::UnpackLimitExceeded);
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| DownloadError::Io(format!("write {}: {e}", tmp_path.display())))?;
        }
        writer
            .flush()
            .map_err(|e| DownloadError::Io(format!("flush {}: {e}", tmp_path.display())))?;
        writer
            .into_inner()
            .map_err(|e| DownloadError::Io(format!("flush {}: {}", tmp_path.display(), e.error())))?
            .sync_all()
            .map_err(|e| DownloadError::Io(format!("sync {}: {e}", tmp_path.display())))?;
        Ok(())
    })();

    if let Err(e) = unpack_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    fs::rename(&tmp_path, dest_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        DownloadError::Io(format!("rename {}: {e}", dest_path.display()))
    })
}

/// Unpack any missing or damaged included files from `resources_dir` (e.g. `app/resources/models/`)
/// into `models_dir`, verifying each `.gz` file's SHA-256 and size first.
/// Returns the list of file names that were unpacked.
pub fn unpack_included(resources_dir: &Path, models_dir: &Path) -> Result<Vec<String>, String> {
    fs::create_dir_all(models_dir)
        .map_err(|e| format!("cannot create models dir {}: {e}", models_dir.display()))?;

    let mut unpacked = Vec::new();
    for spec in catalog().included_files() {
        let dest = models_dir.join(&spec.file);
        if is_valid_unpacked_file(&dest) {
            continue;
        }
        let gz_name = format!("{}.gz", spec.file);
        let gz_path = resources_dir.join(&gz_name);
        if !gz_path.exists() {
            return Err(format!(
                "Missing bundled model {}. Run `cargo run -p tinywispr-core --example fetch_included` first.",
                gz_path.display()
            ));
        }
        verify_and_unpack_gz(&gz_path, &spec, &dest).map_err(|e| format!("{}: {e}", spec.file))?;
        unpacked.push(spec.file);
    }
    Ok(unpacked)
}

/// Remove an installed pack unless it is currently in use by a dictation.
pub fn remove_pack(models_dir: &Path, pack_id: &str, in_use: bool) -> Result<(), String> {
    if in_use {
        return Err("Cannot remove this language pack while a dictation is using it.".into());
    }
    let pack = catalog()
        .pack(pack_id)
        .ok_or_else(|| format!("Unknown language pack: {pack_id}"))?;
    let target = models_dir.join(&pack.file);
    if target.exists() {
        fs::remove_file(&target).map_err(|e| format!("Cannot remove {}: {e}", pack.file))?;
    }
    let _ = fs::remove_file(models_dir.join(format!("{}.gz.part", pack.file)));
    let _ = fs::remove_file(models_dir.join(format!("{}.tmp", pack.file)));
    Ok(())
}

/// Build the configured `ureq` 3 agent (native-tls + PlatformVerifier, system env proxy, timeouts).
fn build_agent(https_only: bool) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::config::Config::builder()
        .https_only(https_only)
        .http_status_as_error(false)
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .new_agent()
}

/// Download a `.gz` file from `url` to `gz_dest` (via `gz_dest.part`), resuming with `Range`,
/// verifying size and SHA-256, and emitting throttled progress updates.
/// Keeps `gz_dest.part` on cancellation; deletes `gz_dest.part` on hash/size mismatch.
pub fn download_gz(
    label: &str,
    url: &str,
    spec: &FileSpec,
    gz_dest: &Path,
    cancel: &AtomicBool,
    opts: &DownloadOptions,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<(), DownloadError> {
    if let Some(parent) = gz_dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| DownloadError::Io(format!("mkdir {}: {e}", parent.display())))?;
    }

    if opts.check_disk_space
        && let Some(dir) = gz_dest.parent()
    {
        let needed = spec.gz_bytes.saturating_mul(3);
        if let Some(avail) = available_disk_space(dir)
            && avail < needed
        {
            let err = DownloadError::InsufficientSpace {
                needed,
                available: avail,
            };
            on_progress(DownloadProgress {
                pack: label.to_string(),
                done: 0,
                total: spec.gz_bytes,
                state: DownloadState::Failed,
                message: Some(err.to_string()),
            });
            return Err(err);
        }
    }

    let mut part_name = gz_dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    part_name.push(".part");
    let part_path = gz_dest.with_file_name(part_name);

    let agent = build_agent(opts.https_only);
    let max_attempts = opts.retry_waits.len() + 1;
    let mut last_err: Option<DownloadError> = None;

    for attempt in 0..max_attempts {
        if cancel.load(Ordering::Relaxed) {
            on_progress(DownloadProgress {
                pack: label.to_string(),
                done: file_len(&part_path),
                total: spec.gz_bytes,
                state: DownloadState::Cancelled,
                message: None,
            });
            return Err(DownloadError::Cancelled);
        }

        let mut existing = file_len(&part_path);
        if existing > spec.gz_bytes {
            let _ = fs::remove_file(&part_path);
            existing = 0;
        }

        if existing < spec.gz_bytes {
            match download_once(
                &agent,
                label,
                url,
                spec.gz_bytes,
                &part_path,
                existing,
                cancel,
                &mut on_progress,
            ) {
                Ok(()) => {}
                Err(AttemptErr::Cancelled) => {
                    on_progress(DownloadProgress {
                        pack: label.to_string(),
                        done: file_len(&part_path),
                        total: spec.gz_bytes,
                        state: DownloadState::Cancelled,
                        message: None,
                    });
                    return Err(DownloadError::Cancelled);
                }
                Err(AttemptErr::Fatal(e)) => {
                    on_progress(DownloadProgress {
                        pack: label.to_string(),
                        done: file_len(&part_path),
                        total: spec.gz_bytes,
                        state: DownloadState::Failed,
                        message: Some(e.to_string()),
                    });
                    return Err(e);
                }
                Err(AttemptErr::Retryable(e)) => {
                    last_err = Some(e);
                    if attempt < opts.retry_waits.len() {
                        let wait = opts.retry_waits[attempt];
                        on_progress(DownloadProgress {
                            pack: label.to_string(),
                            done: file_len(&part_path),
                            total: spec.gz_bytes,
                            state: DownloadState::Waiting,
                            message: Some("Connection interrupted, retrying...".into()),
                        });
                        if sleep_cancelable(wait, cancel) {
                            on_progress(DownloadProgress {
                                pack: label.to_string(),
                                done: file_len(&part_path),
                                total: spec.gz_bytes,
                                state: DownloadState::Cancelled,
                                message: None,
                            });
                            return Err(DownloadError::Cancelled);
                        }
                        continue;
                    } else {
                        let err = last_err
                            .unwrap_or_else(|| DownloadError::Network("Download failed.".into()));
                        on_progress(DownloadProgress {
                            pack: label.to_string(),
                            done: file_len(&part_path),
                            total: spec.gz_bytes,
                            state: DownloadState::Failed,
                            message: Some(err.to_string()),
                        });
                        return Err(err);
                    }
                }
            }
        }

        // Verify full .part file size and SHA-256.
        match verify_gz_file(&part_path, spec) {
            Ok(()) => {
                fs::rename(&part_path, gz_dest)
                    .map_err(|e| DownloadError::Io(format!("rename {}: {e}", gz_dest.display())))?;
                on_progress(DownloadProgress {
                    pack: label.to_string(),
                    done: spec.gz_bytes,
                    total: spec.gz_bytes,
                    state: DownloadState::Done,
                    message: None,
                });
                return Ok(());
            }
            Err(e) => {
                // Section 6.7: a wrong hash deletes the part file and reports it.
                let _ = fs::remove_file(&part_path);
                on_progress(DownloadProgress {
                    pack: label.to_string(),
                    done: 0,
                    total: spec.gz_bytes,
                    state: DownloadState::Failed,
                    message: Some(e.to_string()),
                });
                return Err(e);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| DownloadError::Network("Download failed.".into())))
}

/// Download, verify, and unpack a model file into `models_dir/<spec.file>`.
pub fn download_and_install_file(
    label: &str,
    url: &str,
    spec: &FileSpec,
    models_dir: &Path,
    cancel: &AtomicBool,
    opts: &DownloadOptions,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf, DownloadError> {
    fs::create_dir_all(models_dir)
        .map_err(|e| DownloadError::Io(format!("mkdir {}: {e}", models_dir.display())))?;

    let gz_path = models_dir.join(format!("{}.gz", spec.file));
    let dest_path = models_dir.join(&spec.file);

    // Emit Running up to 100% during download, then unpack before reporting Done.
    download_gz(label, url, spec, &gz_path, cancel, opts, |mut p| {
        if p.state == DownloadState::Done {
            p.state = DownloadState::Running;
        }
        on_progress(p);
    })?;

    let unpack_res = verify_and_unpack_gz(&gz_path, spec, &dest_path);
    let _ = fs::remove_file(&gz_path);
    match unpack_res {
        Ok(()) => {
            on_progress(DownloadProgress {
                pack: label.to_string(),
                done: spec.gz_bytes,
                total: spec.gz_bytes,
                state: DownloadState::Done,
                message: None,
            });
            Ok(dest_path)
        }
        Err(e) => {
            on_progress(DownloadProgress {
                pack: label.to_string(),
                done: 0,
                total: spec.gz_bytes,
                state: DownloadState::Failed,
                message: Some(e.to_string()),
            });
            Err(e)
        }
    }
}

/// Download, verify, and unpack a catalog language pack by id (e.g. `"bn"` or `"fr-de"`).
pub fn download_pack(
    pack_id: &str,
    models_dir: &Path,
    cancel: &AtomicBool,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<PathBuf, DownloadError> {
    let cat = catalog();
    let pack = cat
        .pack(pack_id)
        .ok_or_else(|| DownloadError::Io(format!("Unknown language pack: {pack_id}")))?;
    let url = cat.url_for(&pack.file);
    download_and_install_file(
        pack.id(),
        &url,
        &pack.as_spec(),
        models_dir,
        cancel,
        &DownloadOptions::default(),
        on_progress,
    )
}

enum AttemptErr {
    Cancelled,
    Retryable(DownloadError),
    Fatal(DownloadError),
}

#[allow(clippy::too_many_arguments)]
fn download_once(
    agent: &ureq::Agent,
    label: &str,
    url: &str,
    expected_total: u64,
    part_path: &Path,
    existing: u64,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<(), AttemptErr> {
    let mut req = agent.get(url);
    if existing > 0 {
        req = req.header("Range", format!("bytes={existing}-"));
    }
    let mut res = req.call().map_err(|e| {
        AttemptErr::Retryable(DownloadError::Network(format!("Download error: {e}")))
    })?;

    let status = res.status().as_u16();
    let (mut file, mut done) = match status {
        206 if existing > 0 => {
            let f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(part_path)
                .map_err(|e| AttemptErr::Fatal(DownloadError::Io(format!("open part: {e}"))))?;
            (f, existing)
        }
        200 => {
            // Server ignored Range or this is a fresh download: start from byte 0.
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part_path)
                .map_err(|e| AttemptErr::Fatal(DownloadError::Io(format!("create part: {e}"))))?;
            (f, 0u64)
        }
        416 if existing > 0 => {
            // Stored part length didn't match server range: clear and retry from 0.
            let _ = fs::remove_file(part_path);
            return Err(AttemptErr::Retryable(DownloadError::Network(
                "Server rejected resume range; restarting.".into(),
            )));
        }
        500..=599 | 429 => {
            return Err(AttemptErr::Retryable(DownloadError::Network(format!(
                "Server returned HTTP {status}."
            ))));
        }
        other => {
            return Err(AttemptErr::Fatal(DownloadError::Network(format!(
                "Server returned HTTP {other}."
            ))));
        }
    };

    let mut reader = res.body_mut().as_reader();
    let mut buf = [0u8; 32 * 1024];
    let mut last_emit = Instant::now()
        .checked_sub(PROGRESS_INTERVAL)
        .unwrap_or_else(Instant::now);

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = file.flush();
            return Err(AttemptErr::Cancelled);
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                file.write_all(&buf[..n]).map_err(|e| {
                    AttemptErr::Fatal(DownloadError::Io(format!("write part: {e}")))
                })?;
                done = done.saturating_add(n as u64);
                if last_emit.elapsed() >= PROGRESS_INTERVAL {
                    last_emit = Instant::now();
                    on_progress(DownloadProgress {
                        pack: label.to_string(),
                        done: done.min(expected_total),
                        total: expected_total,
                        state: DownloadState::Running,
                        message: None,
                    });
                }
            }
            Err(e) => {
                let _ = file.flush();
                return Err(AttemptErr::Retryable(DownloadError::Network(format!(
                    "Connection dropped: {e}"
                ))));
            }
        }
    }

    file.flush()
        .map_err(|e| AttemptErr::Fatal(DownloadError::Io(format!("flush part: {e}"))))?;

    if done < expected_total {
        return Err(AttemptErr::Retryable(DownloadError::Network(
            "Download ended early; resuming.".into(),
        )));
    }
    Ok(())
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

fn sleep_cancelable(wait: Duration, cancel: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < wait {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let rem = wait.saturating_sub(start.elapsed());
        std::thread::sleep(rem.min(Duration::from_millis(50)));
    }
    cancel.load(Ordering::Relaxed)
}

#[cfg(windows)]
fn available_disk_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut check = dir;
    while !check.exists() {
        check = check.parent()?;
    }
    let wide: Vec<u16> = check
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(avail)
}

#[cfg(not(windows))]
fn available_disk_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
pub fn system_keyboard_langs() -> Vec<String> {
    use windows_sys::Win32::Globalization::LCIDToLocaleName;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, HKL};

    let count = unsafe { GetKeyboardLayoutList(0, std::ptr::null_mut()) };
    if count <= 0 {
        return Vec::new();
    }
    let mut list: Vec<HKL> = vec![std::ptr::null_mut(); count as usize];
    let got = unsafe { GetKeyboardLayoutList(count, list.as_mut_ptr()) };
    if got <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for hkl in &list[..got as usize] {
        // Low 16 bits of HKL carry the LANGID; LCID is zero-extended LANGID.
        let lcid = (*hkl as usize & 0xFFFF) as u32;
        if lcid == 0 {
            continue;
        }
        let mut buf = [0u16; 85];
        let len = unsafe { LCIDToLocaleName(lcid, buf.as_mut_ptr(), buf.len() as i32, 0) };
        if len > 1 {
            let tag = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
            if !out.contains(&tag) {
                out.push(tag);
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn system_keyboard_langs() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::{BufRead, BufReader as StdBufReader};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn make_fake_tzf_gz(payload: &[u8]) -> (Vec<u8>, FileSpec) {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(payload).expect("gz write");
        let gz = enc.finish().expect("gz finish");
        let mut hasher = Sha256::new();
        hasher.update(&gz);
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let spec = FileSpec {
            file: "test.tzf".into(),
            gz_bytes: gz.len() as u64,
            gz_sha256: hex,
        };
        (gz, spec)
    }

    fn fast_opts() -> DownloadOptions {
        DownloadOptions {
            https_only: false,
            retry_waits: [
                Duration::from_millis(10),
                Duration::from_millis(10),
                Duration::from_millis(10),
            ],
            check_disk_space: true,
        }
    }

    #[test]
    fn catalog_loads_and_pack_selection_works() {
        let cat = catalog();
        assert_eq!(cat.packs.len(), 38);
        assert_eq!(cat.langs.len(), 73);
        assert_eq!(cat.included_files().len(), 4);

        let dir = std::env::temp_dir().join(format!("tinywispr-pack-sel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // No packs installed -> None.
        assert!(cat.pack_for(&dir, "en").is_none());

        // Install en-es-it-pt (4 langs) and en-ru-uk (3 langs, also first in prefer["en"]).
        fs::write(dir.join("en-es-it-pt.tzf"), b"TZF70000000000000000").expect("w1");
        assert_eq!(
            cat.pack_for(&dir, "en").map(PackInfo::id),
            Some("en-es-it-pt")
        );

        fs::write(dir.join("en-ru-uk.tzf"), b"TZF70000000000000000").expect("w2");
        assert_eq!(cat.pack_for(&dir, "en").map(PackInfo::id), Some("en-ru-uk"));

        // Suggested excludes already installed ("en", "es") and unknown ("xx"), keeps uninstalled ("bn", "de").
        let sug = cat.suggested_from_codes(
            &dir,
            &[
                "en-US".into(),
                "bn-BD".into(),
                "de-DE".into(),
                "es-ES".into(),
                "xx-XX".into(),
                "bn-IN".into(),
            ],
        );
        assert_eq!(sug, vec!["bn", "de"]);

        // Partial file must not count as installed.
        fs::write(dir.join("bn.tzf.gz.part"), b"TZF70000000000000000").expect("part");
        assert!(!cat.is_pack_installed(&dir, "bn"));

        // Remove refused while in use, succeeds when idle.
        assert!(remove_pack(&dir, "en-ru-uk", true).is_err());
        assert!(cat.is_pack_installed(&dir, "en-ru-uk"));
        assert!(remove_pack(&dir, "en-ru-uk", false).is_ok());
        assert!(!cat.is_pack_installed(&dir, "en-ru-uk"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_server_resume_206_and_200_fallback_and_wrong_hash_and_cancel() {
        // Use pseudo-random incompressible bytes so the gzipped archive is > 40 KB.
        let mut payload = b"TZF7".to_vec();
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        for _ in 0..48_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            payload.push((state & 0xFF) as u8);
        }
        let (gz, spec) = make_fake_tzf_gz(&payload);
        assert!(gz.len() > 32_768, "expected > 32 KB gzip, got {}", gz.len());

        let dir = std::env::temp_dir().join(format!("tinywispr-dl-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // 1. Resume with 206 Partial Content after an early drop.
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            let gz_clone = gz.clone();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_srv = hits.clone();
            let handle = std::thread::spawn(move || {
                for stream in listener.incoming().take(2) {
                    let mut stream = stream.expect("accept");
                    let mut range_start = 0usize;
                    let mut reader = StdBufReader::new(stream.try_clone().expect("clone"));
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let lower = line.to_ascii_lowercase();
                        if let Some(rest) = lower.strip_prefix("range: bytes=")
                            && let Some((a, _)) = rest.trim().split_once('-')
                        {
                            range_start = a.parse().unwrap_or(0);
                        }
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                    let n = hits_srv.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        // Send first half then drop connection!
                        let half = gz_clone.len() / 2;
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            gz_clone.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(&gz_clone[..half]);
                        let _ = stream.flush();
                    } else {
                        assert!(range_start > 0, "expected Range header on retry");
                        let rem = &gz_clone[range_start..];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            range_start,
                            gz_clone.len() - 1,
                            gz_clone.len(),
                            rem.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(rem);
                        let _ = stream.flush();
                    }
                }
            });

            let sub = dir.join("case1");
            let cancel = AtomicBool::new(false);
            let url = format!("http://{addr}/test.tzf.gz");
            let installed =
                download_and_install_file("test", &url, &spec, &sub, &cancel, &fast_opts(), |_| {})
                    .expect("resume download");
            handle.join().expect("join");
            assert_eq!(hits.load(Ordering::SeqCst), 2);
            assert_eq!(fs::read(&installed).expect("read unpacked"), payload);
        }

        // 2. Server ignores Range and answers 200 OK: must truncate .part and succeed.
        {
            let sub = dir.join("case2");
            fs::create_dir_all(&sub).expect("mkdir");
            // Seed a corrupt partial file so if it weren't truncated on 200, SHA-256 would fail.
            fs::write(sub.join("test.tzf.gz.part"), vec![0xFFu8; 500]).expect("seed part");

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            let gz_clone = gz.clone();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut reader = StdBufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    gz_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&gz_clone);
            });

            let cancel = AtomicBool::new(false);
            let url = format!("http://{addr}/test.tzf.gz");
            let installed =
                download_and_install_file("test", &url, &spec, &sub, &cancel, &fast_opts(), |_| {})
                    .expect("200 fallback");
            handle.join().expect("join");
            assert_eq!(fs::read(&installed).expect("read unpacked"), payload);
        }

        // 3. Wrong SHA-256 deletes the .part file and reports HashMismatch.
        {
            let sub = dir.join("case3");
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            let gz_clone = gz.clone();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut reader = StdBufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    gz_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&gz_clone);
            });

            let mut bad_spec = spec.clone();
            bad_spec.gz_sha256 = "0".repeat(64);
            let cancel = AtomicBool::new(false);
            let url = format!("http://{addr}/test.tzf.gz");
            let err = download_and_install_file(
                "test",
                &url,
                &bad_spec,
                &sub,
                &cancel,
                &fast_opts(),
                |_| {},
            )
            .expect_err("must fail hash");
            handle.join().expect("join");
            assert!(matches!(err, DownloadError::HashMismatch { .. }));
            assert!(!sub.join("test.tzf.gz.part").exists());
            assert!(!sub.join("test.tzf").exists());
        }

        // 4. Cancel mid-stream keeps the .part file and never installs.
        {
            let sub = dir.join("case4");
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            let gz_clone = gz.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_srv = cancel.clone();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut reader = StdBufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    line.clear();
                }
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    gz_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                // Drip chunks slowly until client cancels.
                for chunk in gz_clone.chunks(4096) {
                    if stream.write_all(chunk).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                    if cancel_srv.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });

            let url = format!("http://{addr}/test.tzf.gz");
            let cancel_cb = cancel.clone();
            let err = download_and_install_file(
                "test",
                &url,
                &spec,
                &sub,
                &cancel,
                &fast_opts(),
                move |p| {
                    if p.done > 0 {
                        cancel_cb.store(true, Ordering::Relaxed);
                    }
                },
            )
            .expect_err("must cancel");
            let _ = handle.join();
            assert_eq!(err, DownloadError::Cancelled);
            assert!(sub.join("test.tzf.gz.part").exists());
            assert!(!sub.join("test.tzf").exists());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_and_unpack_enforces_hash_and_size() {
        let mut payload = b"TZF7".to_vec();
        payload.extend_from_slice(&[42u8; 256]);
        let (gz, spec) = make_fake_tzf_gz(&payload);

        let dir =
            std::env::temp_dir().join(format!("tinywispr-unpack-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let gz_path = dir.join("test.tzf.gz");
        let out_path = dir.join("test.tzf");
        fs::write(&gz_path, &gz).expect("write gz");

        verify_and_unpack_gz(&gz_path, &spec, &out_path).expect("unpack");
        assert_eq!(fs::read(&out_path).expect("read"), payload);
        assert!(is_valid_unpacked_file(&out_path));

        // Corrupted magic header fails validation.
        fs::write(&out_path, b"BAD00000000000000000").expect("corrupt");
        assert!(!is_valid_unpacked_file(&out_path));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "hits the live network (HuggingFace)"]
    fn live_fetch_tinypar_verified() {
        let cat = catalog();
        let tinypar = cat
            .base
            .iter()
            .find(|b| b.file == "tinypar.tpar")
            .expect("tinypar in catalog");
        let dir = std::env::temp_dir().join(format!("tinywispr-live-dl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cancel = AtomicBool::new(false);
        let url = cat.url_for(&tinypar.file);
        let out = download_and_install_file(
            "tinypar",
            &url,
            &tinypar.as_spec(),
            &dir,
            &cancel,
            &DownloadOptions::default(),
            |_| {},
        )
        .expect("live download tinypar");
        assert!(is_valid_unpacked_file(&out));
        let _ = fs::remove_dir_all(&dir);
    }
}
