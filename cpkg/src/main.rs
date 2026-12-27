mod i18n;

macro_rules! tr {
    ($key:ident) => {
        i18n::text(i18n::Key::$key)
    };
    ($key:ident, $($name:ident = $value:expr),+ $(,)?) => {
        i18n::format(i18n::Key::$key, &[$((stringify!($name), format!("{}", $value))),+])
    };
}

mod cli;
mod progress;

use cli::{PacmanAction, pacman_action};
use progress::Downloads;

use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::Client as HttpClient;
use reqwest::header::{ACCEPT, AUTHORIZATION, LINK};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsString};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::tempdir;

const OWNER: &str = "wxmyyds";
const REGISTRY: &str = "https://ghcr.io";
const CATALOG_URL: &str = "https://raw.githubusercontent.com/wxmyyds/arch-cloud-pkgs/main/cpkg/packages.json";
const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.manifest.v1+json, application/vnd.oci.image.index.v1+json";
const PKGINFO_ANNOTATION: &str = "org.wxmyyds.cpkg.pkginfo";
const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
const ARTIFACT_MEDIA_TYPE: &str = "application/vnd.wxmyyds.cpkg.v1";
const CONFIG_MEDIA_TYPE: &str = "application/vnd.oci.empty.v1+json";
const LAYER_MEDIA_TYPE: &str = "application/vnd.wxmyyds.cpkg.pkg.v1";
const CLOUD_REPOSITORY: &str = "cloud";

static COLOR_ENABLED: AtomicBool = AtomicBool::new(false);

const ANSI_RESET: &str = "\x1b[0m";
const ANSI_BOLD: &str = "\x1b[0;1m";
const ANSI_BOLD_MAGENTA: &str = "\x1b[1;35m";
const ANSI_BOLD_GREEN: &str = "\x1b[1;32m";
const ANSI_BOLD_BLUE: &str = "\x1b[1;34m";
const ANSI_BOLD_CYAN: &str = "\x1b[1;36m";
const ANSI_GREY: &str = "\x1b[38;5;243m";
const ANSI_BOLD_YELLOW: &str = "\x1b[1;33m";
const ANSI_BOLD_RED: &str = "\x1b[1;31m";

fn color_enabled() -> bool {
    COLOR_ENABLED.load(Ordering::Relaxed)
}

fn set_color(enabled: bool) {
    COLOR_ENABLED.store(enabled, Ordering::Relaxed);
}

fn styled(style: &str, value: impl std::fmt::Display) -> String {
    if color_enabled() {
        format!("{style}{value}{ANSI_RESET}")
    } else {
        value.to_string()
    }
}

fn error_prefix() -> String {
    styled(ANSI_BOLD_RED, tr!(ErrorPrefix))
}

fn print_warning(message: impl std::fmt::Display) {
    eprintln!("{}{}", styled(ANSI_BOLD_YELLOW, tr!(WarningPrefix)), message);
}

fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

fn getcols() -> usize {
    if let Ok(value) = std::env::var("COLUMNS")
        && let Ok(columns) = value.trim_start().parse::<u16>()
    {
        return usize::from(columns);
    }
    if !stdout_is_tty() {
        return 0;
    }
    let mut window = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    // pacman uses STDOUT_FILENO and falls back to 80 columns when ioctl fails.
    let ioctl_ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut window) } == 0;
    if ioctl_ok && window.ws_col > 0 {
        window.ws_col as usize
    } else {
        80
    }
}

fn initialize_locale() {
    // Rust does not initialize the C locale from LC_* variables. strftime must
    // see the same locale that pacman sees for Build Date output.
    unsafe {
        libc::setlocale(libc::LC_ALL, c"".as_ptr());
    }
}

static CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(signal: libc::c_int) {
    // Only async-signal-safe calls: stdout may be locked when Ctrl-C arrives.
    let restore = b"\x1b[?25h\n";
    unsafe {
        libc::write(libc::STDOUT_FILENO, restore.as_ptr().cast(), restore.len());
        libc::_exit(128 + signal);
    }
}

fn hide_cursor() {
    if stdout_is_tty() {
        unsafe {
            for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
                libc::signal(signal, interrupt as *const () as libc::sighandler_t);
            }
        }
        CURSOR_HIDDEN.store(true, Ordering::Relaxed);
        print!("\x1b[?25l");
        let _ = std::io::stdout().flush();
    }
}

fn show_cursor() {
    if CURSOR_HIDDEN.swap(false, Ordering::Relaxed) {
        print!("\x1b[?25h");
        let _ = std::io::stdout().flush();
        unsafe {
            for signal in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
                libc::signal(signal, libc::SIG_DFL);
            }
        }
    }
}

fn client_version() -> &'static str {
    option_env!("CPKG_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

#[derive(Debug, Deserialize)]
struct Catalog {
    schema_version: u32,
    packages: Vec<CatalogPackage>,
}

#[derive(Debug, Clone, Deserialize)]
struct CatalogPackage {
    name: String,
    description: String,
    #[serde(default)]
    depends: Vec<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    groups: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct TagsResponse {
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Descriptor {
    #[serde(rename = "mediaType")]
    media_type: String,
    digest: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mediaType")]
enum OciDocument {
    #[serde(rename = "application/vnd.oci.image.manifest.v1+json")]
    Manifest(Manifest),
    #[serde(rename = "application/vnd.oci.image.index.v1+json")]
    Index(ImageIndex),
}

#[derive(Debug, Deserialize)]
struct Manifest {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    #[serde(rename = "artifactType")]
    artifact_type: String,
    config: Descriptor,
    annotations: HashMap<String, String>,
    layers: Vec<Descriptor>,
}

#[derive(Debug, Deserialize)]
struct ImageIndex {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    manifests: Vec<IndexDescriptor>,
}

#[derive(Debug, Deserialize)]
struct IndexDescriptor {
    #[serde(flatten)]
    descriptor: Descriptor,
    platform: Platform,
}

#[derive(Debug, Deserialize)]
struct Platform {
    os: String,
    architecture: String,
    variant: Option<String>,
}

#[derive(Debug, Clone)]
struct PackageMetadata {
    name: String,
    version: String,
    architecture: String,
    description: String,
    pkginfo: String,
    layer: Layer,
    build_date: Option<u64>,
}

#[derive(Debug, Clone)]
struct Layer {
    digest: String,
    size: u64,
}

#[derive(Debug)]
struct TransactionPackage {
    metadata: PackageMetadata,
    current: Option<String>,
    /// Named on the cpkg command line rather than pulled in as a cloud dependency.
    target: bool,
}

impl TransactionPackage {
    /// A package cpkg pulled in only as a cloud dependency and that is not
    /// installed yet. pacman records every `-U` target as explicitly installed,
    /// so these must be installed with `--asdeps` unless the caller asked for a
    /// specific reason; otherwise `pacman -Rns <package>` leaves them behind.
    fn fresh_dependency(&self) -> bool {
        !self.target && self.current.is_none()
    }
}

struct RegistryClient {
    http: HttpClient,
    repository: String,
    token: String,
}

impl Catalog {
    fn load(http: &HttpClient) -> Result<Self> {
        let mut catalog = http
            .get(CATALOG_URL)
            .send()?
            .error_for_status()?
            .json::<Self>()
            .context(tr!(CatalogParseFailed))?;
        ensure!(catalog.schema_version == 1, "{}", tr!(CatalogVersionUnsupported, version = catalog.schema_version));
        ensure!(!catalog.packages.is_empty(), "{}", tr!(CatalogEmpty));
        for package in &catalog.packages {
            ensure!(valid_package_name(&package.name), "{}", tr!(CatalogInvalidPackageName, name = package.name));
        }
        catalog.packages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(catalog)
    }

    fn find(&self, name: &str) -> Result<&CatalogPackage> {
        self.packages
            .iter()
            .find(|package| package.name == name)
            .with_context(|| tr!(TargetNotFound, target = name))
    }
}

impl RegistryClient {
    fn new(http: HttpClient, package: &CatalogPackage) -> Result<Self> {
        let repository = format!("{OWNER}/{}", package.name);
        let scope = format!("repository:{repository}:pull");
        let response = http
            .get(format!("{REGISTRY}/token"))
            .query(&[("service", "ghcr.io"), ("scope", scope.as_str())])
            .send()?
            .error_for_status()?
            .json::<TokenResponse>()
            .context(tr!(GhcrTokenFailed))?;
        Ok(Self { http, repository, token: response.token })
    }

    fn auth(&self, request: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        request.header(AUTHORIZATION, format!("Bearer {}", self.token))
    }

    fn tags(&self) -> Result<Vec<String>> {
        let first = format!("{REGISTRY}/v2/{}/tags/list?n=1000", self.repository);
        let mut next = Some(first);
        let mut visited = HashSet::new();
        let mut tags = Vec::new();
        while let Some(url) = next.take() {
            ensure!(visited.insert(url.clone()), "{}", tr!(GhcrRepeatedPagination));
            let response = self.auth(self.http.get(&url)).send()?.error_for_status()?;
            let link = response
                .headers()
                .get(LINK)
                .map(|value| value.to_str().context(tr!(GhcrUnexpectedPagination)))
                .transpose()?
                .map(str::to_owned);
            let page: TagsResponse = response.json().context(tr!(GhcrTagsFailed))?;
            tags.extend(page.tags);
            next = match link.as_deref().and_then(next_link) {
                Some(link) if link.starts_with("/v2/") => Some(format!("{REGISTRY}{link}")),
                Some(link) if link.starts_with("https://ghcr.io/v2/") => Some(link.to_owned()),
                Some(_) => bail!("{}", tr!(GhcrUnexpectedPagination)),
                None => None,
            };
        }
        Ok(tags)
    }

    fn latest_version(&self) -> Result<String> {
        let mut versions = self.tags()?.into_iter().filter_map(decode_tag);
        let mut latest = versions.next().context(tr!(GhcrNoVersions))?;
        for candidate in versions {
            if vercmp(&candidate, &latest)? > 0 {
                latest = candidate;
            }
        }
        Ok(latest)
    }

    fn metadata(&self, version: &str, expected_name: &str) -> Result<PackageMetadata> {
        let tag = encode_tag(version)?;
        let url = format!("{REGISTRY}/v2/{}/manifests/{tag}", self.repository);
        let response = self.auth(self.http.get(url)).header(ACCEPT, MANIFEST_ACCEPT).send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            bail!("{}", tr!(GhcrVersionNotFound, version = version));
        }
        let document = response.error_for_status()?.bytes()?;
        resolve_metadata(&document, version, expected_name, std::env::consts::OS, std::env::consts::ARCH, |descriptor| {
            let url = format!("{REGISTRY}/v2/{}/manifests/{}", self.repository, descriptor.digest);
            let response = self.auth(self.http.get(url)).header(ACCEPT, MANIFEST_MEDIA_TYPE).send()?.error_for_status()?;
            Ok(response.bytes()?.to_vec())
        })
    }

    fn download(&self, metadata: &PackageMetadata, directory: &Path, progress: &mut Downloads) -> Result<PathBuf> {
        let url = format!("{REGISTRY}/v2/{}/blobs/{}", self.repository, metadata.layer.digest);
        let response = self.auth(self.http.get(url)).send()?.error_for_status()?;
        let digest_hex = metadata.layer.digest.strip_prefix("sha256:").context(tr!(DownloadDigestMalformed))?;
        let filename = format!("{}-{digest_hex}.pkg.tar.zst", metadata.name);
        let path = directory.join(filename);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
            .context(tr!(DownloadFileCreateFailed))?;
        let mut response = response;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 128 * 1024];
        let mut copied = 0u64;
        loop {
            let count = response.read(&mut buffer).context(tr!(DownloadBlobReadFailed))?;
            if count == 0 { break; }
            file.write_all(&buffer[..count])?;
            hasher.update(&buffer[..count]);
            copied += count as u64;
            progress.update(copied)?;
        }
        file.flush()?;
        ensure!(copied == metadata.layer.size, "{}", tr!(DownloadSizeMismatch, expected = metadata.layer.size, actual = copied));
        let actual_digest = format!("sha256:{:x}", hasher.finalize());
        ensure!(actual_digest == metadata.layer.digest, "{}", tr!(DownloadDigestMismatch));
        Ok(path)
    }
}

fn native_oci_architecture(os: &str, arch: &str) -> Result<&'static str> {
    ensure!(os == "linux", "{}", tr!(OciPlatformUnsupported, os = os, architecture = arch));
    match arch {
        "x86_64" => Ok("amd64"),
        "aarch64" => Ok("arm64"),
        _ => bail!("{}", tr!(OciPlatformUnsupported, os = os, architecture = arch)),
    }
}

fn validate_descriptor(descriptor: &Descriptor, media_type: &str) -> Result<()> {
    ensure!(descriptor.media_type == media_type && descriptor.size > 0, "{}", tr!(OciDescriptorInvalid));
    validate_digest(&descriptor.digest)
}

impl ImageIndex {
    fn select(&self, os: &str, arch: &str) -> Result<&Descriptor> {
        let architecture = native_oci_architecture(os, arch)?;
        ensure!(self.schema_version == 2 && !self.manifests.is_empty(), "{}", tr!(OciIndexInvalid));
        let mut platforms = HashSet::new();
        let mut selected = None;
        // Validate every entry before selecting: a broken index must never become a flat-manifest request.
        for entry in &self.manifests {
            validate_descriptor(&entry.descriptor, MANIFEST_MEDIA_TYPE)?;
            let platform = &entry.platform;
            ensure!(platform.os == "linux" && matches!(platform.architecture.as_str(), "amd64" | "arm64"), "{}", tr!(OciIndexInvalid));
            ensure!(platform.variant.is_none() || (platform.architecture == "arm64" && platform.variant.as_deref() == Some("v8")), "{}", tr!(OciIndexInvalid));
            ensure!(platforms.insert(platform.architecture.as_str()), "{}", tr!(OciIndexAmbiguous));
            if platform.architecture == architecture {
                selected = Some(&entry.descriptor);
            }
        }
        selected.with_context(|| tr!(OciIndexPlatformMissing, architecture = architecture))
    }
}

fn resolve_metadata(
    document: &[u8],
    version: &str,
    expected_name: &str,
    os: &str,
    arch: &str,
    mut fetch_manifest: impl FnMut(&Descriptor) -> Result<Vec<u8>>,
) -> Result<PackageMetadata> {
    native_oci_architecture(os, arch)?;
    let document: OciDocument = serde_json::from_slice(document).context(tr!(OciManifestFailed))?;
    let (manifest, indexed) = match document {
        OciDocument::Manifest(manifest) => (manifest, false),
        OciDocument::Index(index) => {
            let descriptor = index.select(os, arch)?;
            let bytes = fetch_manifest(descriptor)?;
            ensure!(bytes.len() as u64 == descriptor.size, "{}", tr!(OciChildSizeMismatch));
            let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
            ensure!(digest == descriptor.digest, "{}", tr!(OciChildDigestMismatch));
            match serde_json::from_slice(&bytes).context(tr!(OciManifestFailed))? {
                OciDocument::Manifest(manifest) => (manifest, true),
                OciDocument::Index(_) => bail!("{}", tr!(OciDescriptorInvalid)),
            }
        }
    };
    ensure!(manifest.schema_version == 2 && manifest.artifact_type == ARTIFACT_MEDIA_TYPE, "{}", tr!(OciManifestInvalid));
    validate_descriptor(&manifest.config, CONFIG_MEDIA_TYPE)?;
    ensure!(manifest.config.size == 2 && manifest.config.digest == format!("sha256:{:x}", Sha256::digest(b"{}")), "{}", tr!(OciManifestInvalid));
    let pkginfo = manifest.annotations.get(PKGINFO_ANNOTATION).context(tr!(OciPkginfoMissing))?.clone();
    let name = pkginfo_field(&pkginfo, "pkgname").context(tr!(PkgNameMissing))?;
    let version_from_pkginfo = pkginfo_field(&pkginfo, "pkgver").context(tr!(PkgVersionMissing))?;
    let architecture = pkginfo_field(&pkginfo, "arch").context(tr!(PkgArchitectureMissing))?;
    let description = pkginfo_field(&pkginfo, "pkgdesc").context(tr!(PkgDescriptionMissing))?;
    let build_date = pkginfo_field(&pkginfo, "builddate").and_then(|value| value.parse().ok());
    ensure!(name == expected_name, "{}", tr!(PkgNameMismatch, expected = expected_name, actual = name));
    ensure!(version_from_pkginfo == version, "{}", tr!(PkgVersionMismatch, tag = version, metadata = version_from_pkginfo));
    // Only flat single-file publications can be architecture-independent.
    ensure!(architecture == arch || (!indexed && architecture == "any"), "{}", tr!(PkgArchitectureMismatch, architecture = architecture));
    ensure!(manifest.layers.len() == 1, "{}", tr!(OciLayerCount));
    let descriptor = &manifest.layers[0];
    ensure!(descriptor.media_type == LAYER_MEDIA_TYPE, "{}", tr!(OciLayerType));
    validate_descriptor(descriptor, LAYER_MEDIA_TYPE)?;
    Ok(PackageMetadata {
        name,
        version: version.to_owned(),
        architecture,
        description,
        pkginfo,
        layer: Layer { digest: descriptor.digest.clone(), size: descriptor.size },
        build_date,
    })
}

fn next_link(header: &str) -> Option<&str> {
    header.split(',').find_map(|part| {
        if !part.contains("rel=\"next\"") && !part.contains("rel=next") {
            return None;
        }
        let start = part.find('<')? + 1;
        let end = part[start..].find('>')? + start;
        Some(part[start..end].trim())
    })
}

fn valid_package_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_')
}

fn encode_tag(version: &str) -> Result<String> {
    ensure!(!version.is_empty(), "{}", tr!(VersionEmpty));
    let mut tag = String::from("v");
    for byte in version.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' {
            tag.push(byte as char);
        } else {
            tag.push('_');
            tag.push_str(&format!("{byte:02X}"));
        }
    }
    ensure!(tag.len() <= 128, "{}", tr!(VersionTagTooLong));
    Ok(tag)
}

fn decode_tag(tag: String) -> Option<String> {
    let encoded = tag.strip_prefix('v')?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'_' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn validate_digest(digest: &str) -> Result<()> {
    let hex = digest.strip_prefix("sha256:").context(tr!(DigestUnsupported))?;
    ensure!(hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)), "{}", tr!(DigestMalformed));
    Ok(())
}

fn pkginfo_values(pkginfo: &str, key: &str) -> Vec<String> {
    pkginfo.lines().filter_map(|line| {
        let (field, value) = line.split_once(" = ")?;
        (field == key).then(|| value.to_owned())
    }).collect()
}

fn pkginfo_field(pkginfo: &str, key: &str) -> Option<String> {
    pkginfo_values(pkginfo, key).into_iter().next()
}

fn pkginfo_size(pkginfo: &str) -> Option<u64> {
    pkginfo_field(pkginfo, "size")?.parse().ok()
}

fn package_filename(metadata: &PackageMetadata) -> String {
    format!("{}-{}-{}.pkg.tar.zst", metadata.name, metadata.version, metadata.architecture)
}

fn package_display_name(metadata: &PackageMetadata) -> String {
    package_filename(metadata).trim_end_matches(".pkg.tar.zst").to_owned()
}

// Same locale-sensitive cell widths as pacman's wcswidth/indentprint. The
// libc crate exposes wchar_t but not the POSIX wcwidth declaration on Linux.
unsafe extern "C" {
    fn wcwidth(character: libc::wchar_t) -> libc::c_int;
}

fn char_display_width(character: char) -> usize {
    // A Rust char is a valid Unicode scalar and Linux wchar_t is 32 bits.
    unsafe { wcwidth(character as libc::wchar_t) }.max(0) as usize
}

fn display_width(value: &str) -> usize {
    value.chars().map(char_display_width).sum()
}

const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];

fn size_unit(bytes: u64) -> (f64, &'static str) {
    let mut divisor = 1.0;
    let mut unit = 0;
    while bytes as f64 / divisor > 2048.0 {
        divisor *= 1024.0;
        unit += 1;
    }
    (divisor, UNITS[unit])
}

fn human_size(bytes: u64) -> (f64, &'static str) {
    let (divisor, unit) = size_unit(bytes);
    (bytes as f64 / divisor, unit)
}

fn format_build_date(timestamp: Option<u64>) -> Option<String> {
    let timestamp = timestamp? as libc::time_t;
    let mut local = unsafe { std::mem::zeroed::<libc::tm>() };
    let local_ptr = unsafe { libc::localtime_r(&timestamp, &mut local) };
    if local_ptr.is_null() {
        return None;
    }
    let mut buffer = [0 as libc::c_char; 128];
    let length = unsafe { libc::strftime(buffer.as_mut_ptr(), buffer.len(), c"%c".as_ptr(), &local) };
    if length == 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, length) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn info_title_width() -> usize {
    [
        i18n::Key::InfoRepository,
        i18n::Key::InfoName,
        i18n::Key::InfoVersion,
        i18n::Key::InfoDescription,
        i18n::Key::InfoArchitecture,
        i18n::Key::InfoUrl,
        i18n::Key::InfoLicenses,
        i18n::Key::InfoGroups,
        i18n::Key::InfoProvides,
        i18n::Key::InfoDepends,
        i18n::Key::InfoOptionalDeps,
        i18n::Key::InfoConflicts,
        i18n::Key::InfoReplaces,
        i18n::Key::InfoDownloadSize,
        i18n::Key::InfoCompressedSize,
        i18n::Key::InfoInstalledSize,
        i18n::Key::InfoPackager,
        i18n::Key::InfoBuildDate,
        i18n::Key::InfoValidatedBy,
        i18n::Key::InfoValidationValue,
    ].into_iter().map(|key| display_width(i18n::text(key))).max().unwrap_or(0)
}

fn wrapped(value: &str, indent: usize, columns: usize) -> String {
    if columns == 0 || indent > columns { return value.to_owned(); }
    let mut line = String::new();
    let mut current = indent;
    for (i, word) in value.split(' ').filter(|word| !word.is_empty()).enumerate() {
        let width = display_width(word);
        if i != 0 {
            if current + 1 + width > columns {
                line.push('\n');
                line.push_str(&" ".repeat(indent));
                current = indent;
            } else {
                line.push(' ');
                current += 1;
            }
        }
        line.push_str(word);
        current += width;
    }
    line
}

// List entries are atomic, separated by two spaces, and wrap at >= cols.
// Carry the display width separately so ANSI escapes never count as cells.
fn list_text(items: impl IntoIterator<Item = (String, usize)>, indent: usize, columns: usize) -> String {
    let mut output = String::new();
    let mut current = indent;
    for (i, (item, width)) in items.into_iter().enumerate() {
        if i != 0 {
            if columns > indent && current + 2 + width >= columns {
                output.push('\n');
                output.push_str(&" ".repeat(indent));
                current = indent;
            } else {
                output.push_str("  ");
                current += 2;
            }
        }
        output.push_str(&item);
        current += width;
    }
    if output.is_empty() { tr!(InfoNone).to_owned() } else { output }
}

fn print_package_info(metadata: &PackageMetadata) {
    let width = info_title_width();
    let indent = width + 3;
    let columns = getcols();
    let field = |label: &str, value: &str| {
        let padding = " ".repeat(width.saturating_sub(display_width(label)));
        println!("{} {}", styled(ANSI_BOLD, format!("{label}{padding} :")), value);
    };
    let string = |label: &str, value: &str| {
        let value = if value.is_empty() { tr!(InfoNone) } else { value };
        field(label, &wrapped(value, indent, columns));
    };
    let list = |label: &str, key: &str| {
        let values = pkginfo_values(&metadata.pkginfo, key).into_iter().map(|value| {
            let cells = display_width(&value);
            (value, cells)
        });
        field(label, &list_text(values, indent, columns));
    };
    let info = |key: &str| pkginfo_field(&metadata.pkginfo, key).unwrap_or_default();
    string(tr!(InfoRepository), CLOUD_REPOSITORY);
    string(tr!(InfoName), &metadata.name);
    string(tr!(InfoVersion), &metadata.version);
    string(tr!(InfoDescription), &metadata.description);
    string(tr!(InfoArchitecture), &metadata.architecture);
    string(tr!(InfoUrl), &info("url"));
    list(tr!(InfoLicenses), "license");
    list(tr!(InfoGroups), "group");
    list(tr!(InfoProvides), "provides");
    list(tr!(InfoDepends), "depend");
    let optional = pkginfo_values(&metadata.pkginfo, "optdepend");
    string(tr!(InfoOptionalDeps), optional.first().map_or(tr!(InfoNone), String::as_str));
    for value in optional.iter().skip(1) {
        println!("{:indent$}{}", "", wrapped(value, indent, columns));
    }
    list(tr!(InfoConflicts), "conflict");
    list(tr!(InfoReplaces), "replaces");
    // Sync packages use the download size's unit for both size rows.
    let (divisor, unit) = size_unit(metadata.layer.size);
    let size = metadata.layer.size as f64 / divisor;
    field(tr!(InfoDownloadSize), &format!("{size:.2} {unit}"));
    let installed = pkginfo_size(&metadata.pkginfo).map(|bytes| {
        let installed = bytes as f64 / divisor;
        format!("{installed:.2} {unit}")
    });
    field(tr!(InfoInstalledSize), installed.as_deref().unwrap_or(tr!(InfoNone)));
    string(tr!(InfoPackager), &info("packager"));
    string(tr!(InfoBuildDate), format_build_date(metadata.build_date).as_deref().unwrap_or(tr!(InfoNone)));
    field(tr!(InfoValidatedBy), tr!(InfoValidationValue));
    println!();
}

fn vercmp(left: &str, right: &str) -> Result<i8> {
    let output = Command::new("vercmp").arg(left).arg(right).output().context(tr!(VercmpRunFailed))?;
    ensure!(output.status.success(), "{}", tr!(VercmpCompareFailed));
    let value = String::from_utf8_lossy(&output.stdout).trim().parse::<i8>()?;
    ensure!((-1..=1).contains(&value), "{}", tr!(VercmpUnexpectedOutput, value = value));
    Ok(value)
}

fn installed_version(package: &str, args: &[OsString]) -> Result<Option<String>> {
    let database_options = args.iter().filter_map(|arg| arg.to_str()).filter(|arg| {
        matches!(arg.split_once('='), Some(("--dbpath" | "--root" | "--config" | "--sysroot", _)))
    });
    let output = Command::new("pacman")
        .arg("-Q").args(database_options).args(["--", package])
        .env("LC_ALL", "C")
        .output()
        .context(tr!(PacmanQueryFailed))?;
    if output.status.success() {
        let stdout = String::from_utf8(output.stdout).context(tr!(PacmanQueryOutputInvalid))?;
        let version = stdout
            .split_whitespace()
            .nth(1)
            .context(tr!(PacmanQueryOutputInvalid))?;
        return Ok(Some(version.to_owned()));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(1)
        && stderr.contains(&format!("package '{package}' was not found"))
    {
        return Ok(None);
    }
    bail!("{}: {}", tr!(PacmanQueryFailed), stderr.trim())
}

fn is_root() -> Result<bool> {
    let output = Command::new("id")
        .arg("-u")
        .output()
        .context(tr!(IdentityCheckFailed))?;
    ensure!(output.status.success(), "{}", tr!(IdentityCheckFailed));
    let uid = String::from_utf8(output.stdout)
        .context(tr!(IdentityCheckFailed))?
        .trim()
        .parse::<u32>()
        .context(tr!(IdentityCheckFailed))?;
    Ok(uid == 0)
}

fn registry_for(http: &HttpClient, catalog: &Catalog, name: &str) -> Result<RegistryClient> {
    RegistryClient::new(http.clone(), catalog.find(name)?)
}

fn print_help() {
    println!("{}", tr!(HelpTitle, version = client_version()));
    println!("\n{}", tr!(HelpOperations));
    println!("{}", tr!(HelpList));
    println!("{}", tr!(HelpInfo));
    println!("{}", tr!(HelpSearch));
    println!("{}", tr!(HelpCheck));
    println!("{}", tr!(HelpInstall));
    println!("{}", tr!(HelpUpgrade));
    println!("\n{}", tr!(HelpLocalOperations));
}

fn print_error(message: impl std::fmt::Display) {
    eprintln!("{}{}", error_prefix(), message);
}

fn installed_suffix(installed: Option<&str>, version: &str) -> String {
    let Some(installed) = installed else { return String::new(); };
    let label = tr!(InstalledMarker);
    let marker = if installed == version {
        format!("[{label}]")
    } else {
        format!("[{label}: {installed}]")
    };
    format!(" {}", styled(ANSI_BOLD_CYAN, marker))
}

fn print_package_listing(http: &HttpClient, package: &CatalogPackage, search: bool, quiet: bool) -> Result<()> {
    if quiet {
        println!("{}", package.name);
        return Ok(());
    }
    let version = RegistryClient::new(http.clone(), package)?.latest_version()?;
    let installed = installed_version(&package.name, &[])?;
    let separator = if search { "/" } else { " " };
    let groups = if search && !package.groups.is_empty() {
        format!(" {}", styled(ANSI_BOLD_BLUE, format!("({})", package.groups.join(" "))))
    } else {
        String::new()
    };
    let marker = installed_suffix(installed.as_deref(), &version);
    let (repo, title, ver, reset) = if color_enabled() {
        (ANSI_BOLD_MAGENTA, ANSI_BOLD, ANSI_BOLD_GREEN, ANSI_RESET)
    } else {
        ("", "", "", "")
    };
    println!("{repo}{CLOUD_REPOSITORY}{separator}{title}{} {ver}{version}{reset}{groups}{marker}", package.name);
    if search { println!("    {}", wrapped(&package.description, 4, getcols())); }
    Ok(())
}

// libalpm uses POSIX extended regular expressions, including locale-specific
// character classes. Only successfully compiled regexes may be freed.
struct SearchPattern<'a> {
    literal: &'a str,
    regex: libc::regex_t,
}

impl<'a> SearchPattern<'a> {
    fn new(literal: &'a str) -> Result<Self> {
        let pattern = CString::new(literal)?;
        let mut regex = std::mem::MaybeUninit::uninit();
        let flags = libc::REG_EXTENDED | libc::REG_NOSUB | libc::REG_ICASE | libc::REG_NEWLINE;
        let result = unsafe { libc::regcomp(regex.as_mut_ptr(), pattern.as_ptr(), flags) };
        ensure!(result == 0, "{}", tr!(SearchFailed, reason = tr!(InvalidRegularExpression)));
        Ok(Self { literal, regex: unsafe { regex.assume_init() } })
    }

    fn matches(&self, package: &CatalogPackage) -> Result<bool> {
        if package.name.contains(self.literal) { return Ok(true); }
        for value in [&package.name, &package.description].into_iter().chain(&package.provides).chain(&package.groups) {
            let value = CString::new(value.as_str())?;
            // REG_NOSUB permits a null match array. Both inputs live through the call.
            if unsafe { libc::regexec(&self.regex, value.as_ptr(), 0, std::ptr::null_mut(), 0) } == 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Drop for SearchPattern<'_> {
    fn drop(&mut self) {
        unsafe { libc::regfree(&mut self.regex); }
    }
}

fn search_packages(http: &HttpClient, queries: &[String], quiet: bool) -> Result<i32> {
    let patterns = queries.iter().map(|query| SearchPattern::new(query)).collect::<Result<Vec<_>>>()?;
    let catalog = Catalog::load(http)?;
    let mut status = 1;
    'packages: for package in &catalog.packages {
        for pattern in &patterns {
            if !pattern.matches(package)? { continue 'packages; }
        }
        print_package_listing(http, package, true, quiet)?;
        status = 0;
    }
    Ok(status)
}

fn list_packages(http: &HttpClient, repositories: &[String], quiet: bool) -> Result<i32> {
    let mut status = 0;
    let mut copies = usize::from(repositories.is_empty());
    for repository in repositories {
        if repository == CLOUD_REPOSITORY {
            copies += 1;
        } else {
            print_error(tr!(RepositoryNotFound, repository = repository));
            status = 1;
        }
    }
    if copies == 0 { return Ok(status); }
    let catalog = Catalog::load(http)?;
    for _ in 0..copies {
        for package in &catalog.packages {
            print_package_listing(http, package, false, quiet)?;
        }
    }
    Ok(status)
}

fn info_target_parts(target: &str) -> (&str, &str, bool) {
    match target.split_once('/') {
        Some((repository, package)) => (repository, package, true),
        None => (CLOUD_REPOSITORY, target, false),
    }
}

fn info_packages(http: &HttpClient, catalog: &Catalog, targets: &[String]) -> Result<i32> {
    let requested = if targets.is_empty() {
        catalog.packages.iter().map(|package| package.name.clone()).collect::<Vec<_>>()
    } else {
        targets.to_vec()
    };
    let mut status = 0;
    for target in requested {
        let (repository, package_name, qualified) = info_target_parts(&target);
        if qualified && repository != CLOUD_REPOSITORY {
            print_error(tr!(RepositoryDoesNotExist, repository = repository));
            print_error(tr!(TargetPackageNotFound, target = target));
            status += 2;
            continue;
        }
        let Some(package) = catalog.packages.iter().find(|package| package.name == package_name) else {
            print_error(tr!(TargetPackageNotFound, target = target));
            status += 1;
            continue;
        };
        let registry = registry_for(http, catalog, &package.name)?;
        let selected = registry.latest_version()?;
        let metadata = registry.metadata(&selected, &package.name)?;
        print_package_info(&metadata);
    }
    Ok(status)
}

fn query_package_name(target: &str) -> &str {
    target.strip_prefix("local/").unwrap_or(target)
}

fn check_updates(http: &HttpClient, catalog: &Catalog, names: &[String], quiet: bool) -> Result<i32> {
    let requested: Vec<&str> = if names.is_empty() {
        catalog.packages.iter().map(|package| package.name.as_str()).collect()
    } else {
        names.iter().map(|name| query_package_name(name)).collect()
    };
    let mut failed = false;
    let mut matched = false;
    for name in requested {
        let Some(current) = installed_version(name, &[])? else {
            if !names.is_empty() {
                print_error(tr!(TargetPackageNotFound, target = name));
                failed = true;
            }
            continue;
        };
        let Some(package) = catalog.packages.iter().find(|package| package.name == name) else { continue; };
        let latest = RegistryClient::new(http.clone(), package)?.latest_version()?;
        if vercmp(&latest, &current)? > 0 {
            if quiet {
                println!("{name}");
            } else if color_enabled() {
                println!("{ANSI_BOLD}{name} {ANSI_BOLD_GREEN}{current}{ANSI_RESET} -> {ANSI_BOLD_GREEN}{latest}{ANSI_RESET}");
            } else {
                println!("{name} {current} -> {latest}");
            }
            matched = true;
        }
    }
    Ok(i32::from(failed || !matched))
}

fn run() -> Result<i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let action = pacman_action(&args)?;
    match action {
        PacmanAction::Help => { print_help(); return Ok(0); }
        PacmanAction::Version => {
            println!("{}", tr!(VersionTitle, version = client_version()));
            return Ok(0);
        }
        _ => {}
    }
    let http = HttpClient::builder().user_agent(format!("cpkg/{}", client_version())).build()?;
    match action {
        PacmanAction::List(repositories, quiet) => list_packages(&http, &repositories, quiet),
        PacmanAction::Info(packages) => info_packages(&http, &Catalog::load(&http)?, &packages),
        PacmanAction::Search(queries, quiet) => search_packages(&http, &queries, quiet),
        PacmanAction::Check(packages, quiet) => check_updates(&http, &Catalog::load(&http)?, &packages, quiet),
        PacmanAction::Transaction { targets, sysupgrade, args } => install_many(&http, &Catalog::load(&http)?, &targets, sysupgrade, &args),
        PacmanAction::Help | PacmanAction::Version => unreachable!(),
    }
}

fn dependency_order(catalog: &Catalog, roots: &[String]) -> Result<Vec<String>> {
    fn visit(
        catalog: &Catalog,
        package: &str,
        visiting: &mut HashSet<String>,
        visited: &mut HashSet<String>,
        ordered: &mut Vec<String>,
    ) -> Result<()> {
        if visited.contains(package) { return Ok(()); }
        ensure!(visiting.insert(package.to_owned()), "{}", tr!(DependencyCycle, package = package));
        let metadata = catalog.find(package)?;
        for dependency in &metadata.depends {
            visit(catalog, dependency, visiting, visited, ordered)?;
        }
        visiting.remove(package);
        visited.insert(package.to_owned());
        ordered.push(package.to_owned());
        Ok(())
    }

    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let mut ordered = Vec::new();
    for root in roots {
        visit(catalog, root, &mut visiting, &mut visited, &mut ordered)?;
    }
    Ok(ordered)
}

fn needs_cloud_confirmation(pacman_args: &[OsString]) -> bool {
    pacman_args.iter().rev().find_map(|arg| match arg.to_str() {
        Some("--noconfirm") => Some(false),
        Some("--confirm") => Some(true),
        _ => None,
    }).unwrap_or(true)
}

fn transaction_size(bytes: i128) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    let mib = if mib.abs() < 0.005 { 0.0 } else { mib };
    format!("{mib:.2} MiB")
}

fn confirmation_accepts(answer: &str) -> bool {
    let answer = answer.trim();
    answer.is_empty() || answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case(tr!(ConfirmYes))
}

fn colon_message(message: &str) -> String {
    if color_enabled() {
        format!("{ANSI_BOLD_BLUE}::{ANSI_BOLD} {message}{ANSI_RESET}")
    } else {
        format!(":: {message}")
    }
}

fn pacman_config(key: &str, args: &[OsString]) -> Result<String> {
    let mut command = Command::new("pacman-conf");
    for arg in args.iter().filter_map(|arg| arg.to_str()) {
        if let Some(root) = arg.strip_prefix("--root=") {
            command.arg(format!("--rootdir={root}"));
        } else if arg.starts_with("--config=") || arg.starts_with("--sysroot=") {
            command.arg(arg);
        }
    }
    let output = command.arg(key).output().context(tr!(PacmanQueryFailed))?;
    ensure!(output.status.success(), "{}: {}", tr!(PacmanQueryFailed), String::from_utf8_lossy(&output.stderr).trim());
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

// pacman -Qi rounds values for display. Use the exact byte count from the
// local database, as in libalpm/be_local.c, before calculating net change.
fn previous_install_size(packages: &[TransactionPackage], args: &[OsString]) -> Result<i128> {
    let mut installed = packages.iter().filter_map(|package| {
        package.current.as_ref().map(|version| (&package.metadata.name, version))
    }).peekable();
    if installed.peek().is_none() { return Ok(0); }
    let db = match args.iter().rev().filter_map(|arg| arg.to_str()).find_map(|arg| arg.strip_prefix("--dbpath=")) {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(pacman_config("DBPath", args)?),
    }.join("local");
    let mut size = 0;
    for (name, version) in installed {
        let path = db.join(format!("{name}-{version}")).join("desc");
        let desc = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        // libalpm omits %SIZE% for a zero-size package.
        if let Some((_, rest)) = desc.split_once("%SIZE%\n") {
            size += i128::from(rest.lines().next().context(tr!(PacmanQueryOutputInvalid))?.parse::<u64>()?);
        }
    }
    Ok(size)
}

fn print_transaction_sizes(rows: &[(&str, String)], columns: usize) {
    let label_width = rows.iter().map(|(label, _)| display_width(label)).max().unwrap_or(0);
    let value_width = rows.iter().map(|(_, value)| display_width(value)).max().unwrap_or(0);
    if columns != 0 && label_width + value_width + 2 > columns {
        print_warning(tr!(InsufficientColumns));
        return;
    }
    for (label, value) in rows {
        let padding = " ".repeat(label_width - display_width(label));
        let title = styled(ANSI_BOLD, format!("{label}{padding}"));
        println!("{title}  {value:>value_width$}");
    }
}

fn confirm_cloud_transaction(packages: &[TransactionPackage], pacman_args: &[OsString]) -> Result<bool> {
    let columns = getcols();
    let download_only = pacman_args.iter().any(|arg| arg == "--downloadonly");
    let download_size = packages.iter().map(|package| i128::from(package.metadata.layer.size)).sum::<i128>();
    let mut rows = vec![(tr!(TransactionDownloadSize), transaction_size(download_size))];
    if !download_only {
        let installed = packages.iter().filter_map(|package| pkginfo_size(&package.metadata.pkginfo)).map(i128::from).sum::<i128>();
        if installed > 0 {
            rows.push((tr!(TransactionInstalledSize), transaction_size(installed)));
            let previous = previous_install_size(packages, pacman_args)?;
            if previous > 0 {
                rows.push((tr!(TransactionNetSize), transaction_size(installed - previous)));
            }
        }
    }
    let header = tr!(TransactionHeader, count = packages.len());
    let mut display_packages = packages.iter().collect::<Vec<_>>();
    display_packages.sort_by(|a, b| a.target.cmp(&b.target).then_with(|| a.metadata.name.cmp(&b.metadata.name)));
    let items = display_packages.into_iter().map(|package| {
        let name = &package.metadata.name;
        let version = format!("-{}", package.metadata.version);
        let width = display_width(name) + display_width(&version);
        (format!("{name}{}", styled(ANSI_GREY, version)), width)
    });
    println!("\n{} {}\n", styled(ANSI_BOLD, &header), list_text(items, display_width(&header) + 1, columns));
    print_transaction_sizes(&rows, columns);
    println!();
    std::io::stdout().flush()?;

    let question = if download_only { tr!(ConfirmDownload) } else { tr!(ConfirmTitle) };
    let prompt = colon_message(&format!("{question}{}", tr!(ConfirmPrompt)));
    if !needs_cloud_confirmation(pacman_args) {
        println!("{prompt}");
        return Ok(true);
    }
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer)? == 0 { return Ok(false); }
    let answer = answer.trim();
    if !answer.is_empty() && !std::io::stdin().is_terminal() { eprintln!("{answer}"); }
    Ok(confirmation_accepts(answer))
}

fn install_many(
    http: &HttpClient,
    catalog: &Catalog,
    targets: &[(String, Option<String>)],
    sysupgrade: bool,
    pacman_args: &[OsString],
) -> Result<i32> {
    let requested: HashMap<_, _> = targets.iter().cloned().collect();
    let roots: Vec<_> = targets.iter().map(|(name, _)| name.clone()).collect();
    let mut order = dependency_order(catalog, &roots)?;
    let cloud_count = order.len();
    if sysupgrade {
        print!("{}", colon_message(&format!("{}\n", tr!(UpgradeHeader))));
        for package in &catalog.packages {
            if !order.contains(&package.name) { order.push(package.name.clone()); }
        }
    }
    let needed = pacman_args.iter().any(|arg| arg == "--needed");
    let mut selected_packages = Vec::new();
    for (index, package) in order.into_iter().enumerate() {
        let current = installed_version(&package, pacman_args)?;
        // System upgrades only consider installed packages, never the entire catalog.
        if index >= cloud_count && current.is_none() { continue; }
        let registry = registry_for(http, catalog, &package)?;
        let target = requested.contains_key(&package);
        let selected = match requested.get(&package) {
            Some(Some(version)) => version.clone(),
            _ => registry.latest_version()?,
        };
        if let Some(version) = &current {
            let cmp = vercmp(&selected, version)?;
            if !target && cmp <= 0 { continue; }
            // An older cloud tag must not downgrade a newer local package
            // unless the caller explicitly selected a version.
            if cmp < 0 && !matches!(requested.get(&package), Some(Some(_))) { continue; }
            if cmp == 0 {
                if needed {
                    print_warning(tr!(UpToDateSkipping, name = package, version = version));
                    continue;
                }
                print_warning(tr!(UpToDateReinstalling, name = package, version = version));
            } else if cmp < 0 {
                print_warning(tr!(Downgrading, name = package, current = version, selected = selected));
            }
        }
        let metadata = registry.metadata(&selected, &package)?;
        selected_packages.push(TransactionPackage { metadata, current, target });
    }
    if selected_packages.is_empty() {
        println!("{}", tr!(NothingToDo));
        return Ok(0);
    }
    execute_transaction(http, catalog, &selected_packages, pacman_args)
}

fn execute_transaction(
    http: &HttpClient,
    catalog: &Catalog,
    packages: &[TransactionPackage],
    pacman_args: &[OsString],
) -> Result<i32> {
    if !confirm_cloud_transaction(packages, pacman_args)? { return Ok(1); }
    let temporary = tempdir()?;
    let mut dependencies = Vec::new();
    let mut install_paths = Vec::new();
    let show_progress = stdout_is_tty()
        && getcols() > 0
        && !pacman_args.iter().filter_map(|arg| arg.to_str()).any(|arg| {
            matches!(arg, "--noprogressbar" | "--debug") || arg.starts_with("--debug=")
        })
        && pacman_config("NoProgressBar", pacman_args)?.is_empty();
    print!("{}", colon_message(&format!("{}\n", tr!(DownloadHeader))));
    let total = packages.iter().map(|package| package.metadata.layer.size).sum();
    let mut progress = Downloads::new(show_progress, packages.len(), total);
    for package in packages {
        let registry = registry_for(http, catalog, &package.metadata.name)?;
        progress.start(&package.metadata)?;
        let download = registry.download(&package.metadata, temporary.path(), &mut progress);
        progress.finish(&package.metadata, download.is_ok())?;
        let path = download?;
        if package.fresh_dependency() {
            dependencies.push(path);
        } else {
            install_paths.push(path);
        }
    }

    // Install fresh cloud dependencies in their own `--asdeps` transaction so
    // pacman records them as dependencies; see TransactionPackage::fresh_dependency.
    // A caller-supplied reason flag keeps everything in one transaction instead.
    if !dependencies.is_empty() && !reason_flag_requested(pacman_args) {
        let status = run_pacman_upgrade(&dependencies, &dependency_install_args(pacman_args))?;
        if status != 0 {
            return Ok(status);
        }
    } else if !dependencies.is_empty() {
        install_paths.extend(dependencies);
    }
    if install_paths.is_empty() {
        return Ok(0);
    }
    run_pacman_upgrade(&install_paths, pacman_args)
}

fn reason_flag_requested(pacman_args: &[OsString]) -> bool {
    pacman_args.iter().any(|arg| matches!(arg.to_str(), Some("--asdeps") | Some("--asexplicit")))
}

fn dependency_install_args(pacman_args: &[OsString]) -> Vec<OsString> {
    let mut args = pacman_args.to_vec();
    args.push(OsString::from("--asdeps"));
    args
}

fn run_pacman_upgrade(paths: &[PathBuf], pacman_args: &[OsString]) -> Result<i32> {
    ensure!(!paths.is_empty(), "{}", tr!(TransactionNoPackages));
    let root = is_root()?;
    let mut command = if root { Command::new("pacman") } else { Command::new("sudo") };
    if !root { command.arg("pacman"); }
    command.arg("-U").args(pacman_args).arg("--").args(paths);
    show_cursor();
    let status = command.status()?;
    Ok(status.code().unwrap_or(1))
}

fn main() {
    initialize_locale();
    unsafe {
        // Match pacman: a closed stdout pipe terminates with SIGPIPE (141),
        // rather than turning a println! write error into a Rust panic.
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    hide_cursor();
    let result = run();
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            if error.is::<cli::OptionError>() {
                eprintln!("{error}");
            } else {
                print_error(format_args!("{error:#}"));
            }
            1
        }
    };
    show_cursor();
    std::process::exit(status);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_fixture(arch: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST_MEDIA_TYPE,
            "artifactType": ARTIFACT_MEDIA_TYPE,
            "config": {
                "mediaType": CONFIG_MEDIA_TYPE,
                "digest": format!("sha256:{:x}", Sha256::digest(b"{}")),
                "size": 2
            },
            "annotations": {
                "org.wxmyyds.cpkg.pkginfo": format!("pkgname = cirrus\npkgver = 1:2.0-3\narch = {arch}\npkgdesc = Cirrus Music\n")
            },
            "layers": [{"mediaType": LAYER_MEDIA_TYPE, "digest": format!("sha256:{}", "a".repeat(64)), "size": 100}]
        })).unwrap()
    }

    fn index_entry(architecture: &str, leaf: &[u8]) -> serde_json::Value {
        serde_json::json!({
            "mediaType": MANIFEST_MEDIA_TYPE,
            "digest": format!("sha256:{:x}", Sha256::digest(leaf)),
            "size": leaf.len(),
            "platform": {"os": "linux", "architecture": architecture}
        })
    }

    fn index_fixture(entries: Vec<serde_json::Value>) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": entries
        })).unwrap()
    }

    #[test]
    fn index_resolves_only_the_requested_native_leaf_by_digest() {
        let x86 = manifest_fixture("x86_64");
        let arm = manifest_fixture("aarch64");
        let entries = vec![index_entry("amd64", &x86), index_entry("arm64", &arm)];
        let document = index_fixture(entries.clone());
        for (arch, leaf, entry) in [("x86_64", &x86, &entries[0]), ("aarch64", &arm, &entries[1])] {
            let mut requests = 0;
            let metadata = resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", arch, |descriptor| {
                requests += 1;
                assert_eq!(descriptor.digest, entry["digest"].as_str().unwrap());
                assert_eq!(descriptor.size, leaf.len() as u64);
                Ok(leaf.clone())
            }).unwrap();
            assert_eq!(requests, 1);
            assert_eq!(metadata.architecture, arch);
            assert_eq!(metadata.name, "cirrus");
        }
    }

    #[test]
    fn index_missing_native_architecture_never_fetches_another_architecture() {
        let document = index_fixture(vec![index_entry("amd64", &manifest_fixture("x86_64"))]);
        assert!(resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", "aarch64", |_| {
            panic!("missing native platform must fail before fetching a leaf")
        }).is_err());
    }

    #[test]
    fn index_rejects_wrong_unknown_or_missing_platforms() {
        let entry = index_entry("arm64", &manifest_fixture("aarch64"));
        let mut wrong_os = entry.clone();
        wrong_os["platform"]["os"] = "windows".into();
        let mut unknown_arch = entry.clone();
        unknown_arch["platform"]["architecture"] = "unknown".into();
        let mut any_arch = entry.clone();
        any_arch["platform"]["architecture"] = "any".into();
        let mut missing = entry.clone();
        missing.as_object_mut().unwrap().remove("platform");
        let mut wrong_variant = entry;
        wrong_variant["platform"]["variant"] = "v7".into();
        for invalid in [wrong_os, unknown_arch, any_arch, missing, wrong_variant] {
            let document = index_fixture(vec![invalid]);
            assert!(resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", "aarch64", |_| {
                panic!("invalid platform must fail before fetching")
            }).is_err());
        }
    }

    #[test]
    fn index_rejects_ambiguous_platforms_including_arm64_variants() {
        let entry = index_entry("arm64", &manifest_fixture("aarch64"));
        let mut variant = entry.clone();
        variant["platform"]["variant"] = "v8".into();
        for duplicate in [entry.clone(), variant] {
            let document = index_fixture(vec![entry.clone(), duplicate]);
            assert!(resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", "aarch64", |_| {
                panic!("ambiguous platform must fail before fetching")
            }).is_err());
        }
    }

    #[test]
    fn index_validates_all_descriptors_and_never_decodes_a_malformed_index_as_flat() {
        let entry = index_entry("amd64", &manifest_fixture("x86_64"));
        let mut wrong_type = entry.clone();
        wrong_type["mediaType"] = LAYER_MEDIA_TYPE.into();
        let mut bad_digest = entry.clone();
        bad_digest["digest"] = "sha256:bad".into();
        let mut empty = entry.clone();
        empty["size"] = 0.into();
        let mut missing_size = entry.clone();
        missing_size.as_object_mut().unwrap().remove("size");
        let mut invalid_documents = vec![index_fixture(vec![])];
        for invalid in [wrong_type, bad_digest, empty, missing_size] {
            // The requested valid entry cannot hide a broken descriptor for another platform.
            invalid_documents.push(index_fixture(vec![index_entry("arm64", &manifest_fixture("aarch64")), invalid]));
        }
        let mut schema: serde_json::Value = serde_json::from_slice(&index_fixture(vec![entry])).unwrap();
        schema["schemaVersion"] = 1.into();
        invalid_documents.push(serde_json::to_vec(&schema).unwrap());
        schema.as_object_mut().unwrap().remove("manifests");
        schema["layers"] = serde_json::json!([]);
        invalid_documents.push(serde_json::to_vec(&schema).unwrap());
        for document in invalid_documents {
            assert!(resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", "aarch64", |_| {
                panic!("malformed index must fail before fetching")
            }).is_err());
        }
    }

    #[test]
    fn index_verifies_fetched_manifest_size_and_digest_before_decoding() {
        let leaf = manifest_fixture("aarch64");
        let document = index_fixture(vec![index_entry("arm64", &leaf)]);
        let mut same_size_wrong_digest = leaf.clone();
        same_size_wrong_digest[0] = b' ';
        for invalid in [Vec::new(), same_size_wrong_digest] {
            assert!(resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", "aarch64", |_| Ok(invalid.clone())).is_err());
        }
    }

    #[test]
    fn index_rejects_leaf_media_type_nested_index_and_architecture_mismatch() {
        let mut wrong_type: serde_json::Value = serde_json::from_slice(&manifest_fixture("aarch64")).unwrap();
        wrong_type["mediaType"] = "application/json".into();
        for leaf in [
            manifest_fixture("x86_64"),
            manifest_fixture("any"),
            index_fixture(vec![index_entry("arm64", &manifest_fixture("aarch64"))]),
            serde_json::to_vec(&wrong_type).unwrap(),
        ] {
            let document = index_fixture(vec![index_entry("arm64", &leaf)]);
            assert!(resolve_metadata(&document, "1:2.0-3", "cirrus", "linux", "aarch64", |_| Ok(leaf.clone())).is_err());
        }
    }

    #[test]
    fn flat_manifests_preserve_single_file_and_architecture_independent_packages() {
        for (host, package) in [("x86_64", "x86_64"), ("aarch64", "aarch64"), ("x86_64", "any"), ("aarch64", "any")] {
            let metadata = resolve_metadata(&manifest_fixture(package), "1:2.0-3", "cirrus", "linux", host, |_| {
                panic!("flat manifest must not fetch a child")
            }).unwrap();
            assert_eq!(metadata.architecture, package);
        }
        assert!(resolve_metadata(&manifest_fixture("x86_64"), "1:2.0-3", "cirrus", "linux", "aarch64", |_| unreachable!()).is_err());
        assert!(resolve_metadata(&manifest_fixture("aarch64"), "1:2.0-3", "wrong-name", "linux", "aarch64", |_| unreachable!()).is_err());
        assert!(resolve_metadata(&manifest_fixture("aarch64"), "2.0-3", "cirrus", "linux", "aarch64", |_| unreachable!()).is_err());
    }

    #[test]
    fn flat_manifests_reject_invalid_schema_config_and_layers() {
        let valid: serde_json::Value = serde_json::from_slice(&manifest_fixture("x86_64")).unwrap();
        for (field, value) in [
            ("schemaVersion", serde_json::json!(1)),
            ("mediaType", serde_json::json!("application/json")),
            ("artifactType", serde_json::json!("unknown")),
            ("config", serde_json::json!({"mediaType": CONFIG_MEDIA_TYPE, "digest": format!("sha256:{}", "a".repeat(64)), "size": 2})),
            ("layers", serde_json::json!([])),
            ("layers", serde_json::json!([{"mediaType": LAYER_MEDIA_TYPE, "digest": "sha256:bad", "size": 100}])),
            ("layers", serde_json::json!([{"mediaType": LAYER_MEDIA_TYPE, "digest": format!("sha256:{}", "a".repeat(64)), "size": 0}])),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(resolve_metadata(&serde_json::to_vec(&invalid).unwrap(), "1:2.0-3", "cirrus", "linux", "x86_64", |_| unreachable!()).is_err());
        }
    }

    #[test]
    fn client_platform_support_is_explicit() {
        assert_eq!(native_oci_architecture("linux", "x86_64").unwrap(), "amd64");
        assert_eq!(native_oci_architecture("linux", "aarch64").unwrap(), "arm64");
        for (os, arch) in [("windows", "x86_64"), ("linux", "riscv64"), ("unknown", "unknown")] {
            assert!(resolve_metadata(&manifest_fixture("any"), "1:2.0-3", "cirrus", os, arch, |_| unreachable!()).is_err());
        }
    }

    #[test]
    fn pacman_style_confirmation_defaults_to_yes() {
        assert!(confirmation_accepts(""));
        assert!(confirmation_accepts("y"));
        assert!(confirmation_accepts(tr!(ConfirmYes)));
        assert!(!confirmation_accepts("确认"));
        assert!(!confirmation_accepts("n"));
        assert!(!confirmation_accepts("no"));
    }

    #[test]
    fn only_explicit_noconfirm_skips_cloud_confirmation() {
        assert!(needs_cloud_confirmation(&[]));
        assert!(!needs_cloud_confirmation(&[OsString::from("--noconfirm")]));
        assert!(needs_cloud_confirmation(&[OsString::from("--color=always")]));
        assert!(needs_cloud_confirmation(&["--noconfirm".into(), "--confirm".into()]));
    }

    fn action(args: &[&str]) -> Result<PacmanAction> {
        pacman_action(&args.iter().copied().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn sync_flags_work_before_and_after_the_operation() {
        for args in [vec!["-Syu"], vec!["-uyS"], vec!["--sync", "--refresh", "--sysupgrade"]] {
            assert!(matches!(action(&args), Ok(PacmanAction::Transaction { sysupgrade: true, .. })));
        }
        assert!(matches!(action(&["-Syyu", "--noconfirm"]), Ok(PacmanAction::Transaction { args, .. })
            if args == vec![OsString::from("--noconfirm")]));
        assert!(matches!(action(&["-q", "-Qu"]), Ok(PacmanAction::Check(names, true)) if names.is_empty()));
        assert!(matches!(action(&["-Slq", "cloud"]), Ok(PacmanAction::List(names, true)) if names == ["cloud"]));
        assert!(matches!(action(&["-Si", "cloud/cpkg"]), Ok(PacmanAction::Info(names)) if names == ["cloud/cpkg"]));
    }

    #[test]
    fn search_accepts_multiple_patterns_and_honors_end_of_options() {
        for args in [vec!["-Ss", "clavis", "qt"], vec!["--sync", "--search", "clavis", "qt"]] {
            assert!(matches!(action(&args), Ok(PacmanAction::Search(names, false)) if names == ["clavis", "qt"]));
        }
        assert!(matches!(action(&["-Ssq", "--", "-h", "--version"]), Ok(PacmanAction::Search(names, true)) if names == ["-h", "--version"]));
        assert!(matches!(action(&["-V"]), Ok(PacmanAction::Version)));
        assert!(matches!(action(&["-h", "--color=bad"]), Ok(PacmanAction::Help)));
        assert!(matches!(action(&["-S", "--config", "--noconfirm", "cpkg"]), Ok(PacmanAction::Transaction { args, .. }) if needs_cloud_confirmation(&args)));
    }

    #[test]
    fn invalid_options_and_conflicts_are_rejected_before_network_access() {
        for args in [vec![], vec!["-S"], vec!["-SQ"], vec!["-Sli"], vec!["-Ssu"], vec!["-Siu"],
            vec!["-S", "--upgrades"], vec!["-Q", "--sysupgrade"], vec!["-Sl", "--debug=3"],
            vec!["-Sl", "--ask=x"], vec!["-Sl", "--color=invalid"], vec!["-S", "--asdeps", "--asexplicit", "cpkg"]] {
            assert!(action(&args).is_err(), "{args:?}");
        }
        for args in [vec!["-Z"], vec!["-b"], vec!["--color"], vec!["--search=clavis"], vec!["--bogus"]] {
            assert!(action(&args).unwrap_err().is::<cli::OptionError>());
        }
    }

    #[test]
    fn wrapping_preserves_words_and_list_separators() {
        assert_eq!(wrapped("one two three", 4, 11), "one two\n    three");
        assert_eq!(wrapped("one  two", 4, 0), "one  two");
        assert_eq!(wrapped("one two three", 4, 3), "one two three");
        let items = || [("a".to_owned(), 1), ("b".to_owned(), 1)];
        assert_eq!(list_text(items(), 4, 8), "a\n    b");
        assert_eq!(list_text(items(), 4, 9), "a  b");
        assert_eq!(list_text(items(), 4, 0), "a  b");
    }

    #[test]
    fn pacman_size_and_version_boundaries() {
        assert_eq!(human_size(2048), (2048.0, "B"));
        assert_eq!(human_size(2049).1, "KiB");
        assert_eq!(human_size(2048 * 1024).1, "KiB");
        assert_eq!(human_size(2048 * 1024 + 1).1, "MiB");
        assert_eq!(transaction_size(-1), "0.00 MiB");
        assert_eq!(transaction_size(-1048576), "-1.00 MiB");
        assert_eq!(installed_suffix(None, "2"), "");
        assert_eq!(installed_suffix(Some("2"), "2"), format!(" [{}]", tr!(InstalledMarker)));
        assert_eq!(installed_suffix(Some("1"), "2"), format!(" [{}: 1]", tr!(InstalledMarker)));
    }

    #[test]
    fn non_cloud_commands_are_rejected() {
        let subcommand = [OsString::from("install"), OsString::from("clavis-shell")];
        assert!(pacman_action(&subcommand).is_err());
        let removal = [OsString::from("-Rns"), OsString::from("local-only-package")];
        assert!(pacman_action(&removal).is_err());
    }

    #[test]
    fn search_matches_package_name_and_description_case_insensitively() {
        let package = CatalogPackage {
            name: "clavis-shell".to_owned(),
            description: "Clavis qml/Qt6 shell".to_owned(),
            depends: Vec::new(),
            provides: vec!["desktop-shell".to_owned()],
            groups: vec!["desktop".to_owned()],
        };
        for pattern in ["CLAVIS", "qml", "^desktop-shell$", "^desktop$", "qt[[:digit:]]"] {
            assert!(SearchPattern::new(pattern).unwrap().matches(&package).unwrap());
        }
        assert!(!SearchPattern::new("wechat").unwrap().matches(&package).unwrap());
        assert!(SearchPattern::new("[").is_err());
    }

    #[test]
    fn clavis_dependency_order_includes_all_runtime_packages() {
        let catalog: Catalog = serde_json::from_str(include_str!("../packages.json")).unwrap();
        let order = dependency_order(&catalog, &["clavis-shell".to_owned()]).unwrap();
        assert_eq!(order, vec!["libcava", "clavis-shell"].into_iter().map(str::to_owned).collect::<Vec<_>>());
    }

    fn transaction_metadata(name: &str) -> PackageMetadata {
        PackageMetadata {
            name: name.to_owned(),
            version: "1.0-1".to_owned(),
            architecture: "x86_64".to_owned(),
            description: String::new(),
            pkginfo: String::new(),
            layer: Layer { digest: String::new(), size: 0 },
            build_date: None,
        }
    }

    #[test]
    fn only_unrequested_fresh_packages_install_as_dependencies() {
        let fresh_dependency = TransactionPackage { metadata: transaction_metadata("libcava"), current: None, target: false };
        assert!(fresh_dependency.fresh_dependency());

        let requested = TransactionPackage { metadata: transaction_metadata("clavis-shell"), current: None, target: true };
        assert!(!requested.fresh_dependency());

        // Upgrades keep the reason pacman already recorded, so they stay explicit.
        let installed = TransactionPackage {
            metadata: transaction_metadata("libcava"),
            current: Some("1.0.0-1".to_owned()),
            target: false,
        };
        assert!(!installed.fresh_dependency());
    }

    #[test]
    fn dependency_transaction_forces_deps_unless_caller_picks_a_reason() {
        let args = vec![OsString::from("--noconfirm")];
        assert!(!reason_flag_requested(&args));
        assert_eq!(dependency_install_args(&args), vec![OsString::from("--noconfirm"), OsString::from("--asdeps")]);
        assert!(reason_flag_requested(&[OsString::from("--asdeps")]));
        assert!(reason_flag_requested(&[OsString::from("--asexplicit")]));
        assert!(!reason_flag_requested(&[OsString::from("--color=always")]));
    }

    #[test]
    fn pacman_install_parses_package_equals_version_and_options() {
        let args = [
            OsString::from("-S"),
            OsString::from("clavis-shell=1.2.3-1"),
            OsString::from("libcava"),
            OsString::from("--noconfirm"),
        ];
        let PacmanAction::Transaction { targets, sysupgrade, args } = pacman_action(&args).unwrap() else {
            panic!("expected an install transaction");
        };
        assert!(!sysupgrade);
        assert_eq!(targets, vec![("clavis-shell".to_owned(), Some("1.2.3-1".to_owned())), ("libcava".to_owned(), None)]);
        assert_eq!(args, vec![OsString::from("--noconfirm")]);
    }

    #[test]
    fn version_tags_round_trip_pacman_characters() {
        for version in ["2.0.0-1", "1:1.6.10-1", "1.0+r23-2", "1.0_alpha-1"] {
            assert_eq!(decode_tag(encode_tag(version).unwrap()).as_deref(), Some(version));
        }
    }

    #[test]
    fn ignores_non_cpkg_tags() {
        assert_eq!(decode_tag("latest".to_owned()), None);
        assert_eq!(decode_tag("v1_0".to_owned()), None);
    }

    #[test]
    fn parses_pkginfo_fields() {
        let info = "pkgname = demo\npkgver = 1:2.0-3\ndepend = glibc\ndepend = zlib\noptdepend = jq: for JSON preview\nsize = 123456\n";
        assert_eq!(pkginfo_field(info, "pkgname").as_deref(), Some("demo"));
        assert_eq!(pkginfo_field(info, "pkgver").as_deref(), Some("1:2.0-3"));
        assert_eq!(pkginfo_values(info, "depend"), ["glibc", "zlib"].into_iter().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(pkginfo_values(info, "optdepend"), vec!["jq: for JSON preview".to_owned()]);
        assert_eq!(pkginfo_size(info), Some(123456));
    }

    #[test]
    fn formats_pacman_package_filename() {
        let metadata = PackageMetadata {
            name: "demo".to_owned(),
            version: "1:2.0-3".to_owned(),
            architecture: "x86_64".to_owned(),
            description: String::new(),
            pkginfo: String::new(),
            layer: Layer { digest: String::new(), size: 0 },
            build_date: None,
        };
        assert_eq!(package_filename(&metadata), "demo-1:2.0-3-x86_64.pkg.tar.zst");
    }

    #[test]
    fn rejects_invalid_digests() {
        assert!(validate_digest("sha256:xyz").is_err());
        assert!(validate_digest(&format!("sha256:{}", "A".repeat(64))).is_err());
        assert!(validate_digest(&format!("sha256:{}", "a".repeat(64))).is_ok());
    }
}
