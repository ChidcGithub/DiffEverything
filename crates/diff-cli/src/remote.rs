#[cfg(feature = "remote")]
use anyhow::Context;
use anyhow::Result;
#[cfg(feature = "remote")]
use base64::Engine;
#[cfg(feature = "remote")]
use std::fs;
#[cfg(feature = "remote")]
use std::io::{Read, Write};
#[cfg(feature = "remote")]
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use url::Url;

#[cfg_attr(not(feature = "remote"), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub struct RemoteAuth {
    pub user: Option<String>,
    pub password: Option<String>,
    pub sftp_known_hosts: Option<PathBuf>,
}

#[cfg_attr(not(feature = "remote"), allow(dead_code))]
#[derive(Debug, Clone)]
struct RemoteSpec {
    url: Url,
    webdav: bool,
}

impl RemoteSpec {
    fn parse(spec: &str) -> Option<Self> {
        let webdav = spec.starts_with("webdav://") || spec.starts_with("webdavs://");
        let normalized = if spec.starts_with("webdav://") {
            spec.replacen("webdav://", "http://", 1)
        } else if spec.starts_with("webdavs://") {
            spec.replacen("webdavs://", "https://", 1)
        } else {
            spec.to_string()
        };
        let url = Url::parse(&normalized).ok()?;
        if !matches!(url.scheme(), "http" | "https" | "sftp" | "smb") {
            return None;
        }
        url.host_str()?;
        Some(Self { url, webdav })
    }

    #[cfg(feature = "remote")]
    fn file_name(&self) -> String {
        let name = self
            .url
            .path_segments()
            .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
            .map(|segment| segment.replace('%', "_").replace(['/', '\\', ':'], "_"))
            .unwrap_or_default();
        if safe_remote_name(&name) {
            name
        } else {
            "remote.bin".to_string()
        }
    }

    #[cfg(feature = "remote")]
    fn credentials(&self, auth: &RemoteAuth) -> (Option<String>, Option<String>) {
        let user = auth
            .user
            .clone()
            .or_else(|| (!self.url.username().is_empty()).then(|| self.url.username().to_string()));
        let password = auth
            .password
            .clone()
            .or_else(|| self.url.password().map(str::to_string));
        (user, password)
    }

    #[cfg(feature = "remote")]
    fn fetch(&self, destination: &Path, auth: &RemoteAuth) -> Result<()> {
        match self.url.scheme() {
            "http" | "https" => self.fetch_http(destination, auth),
            "sftp" => self.fetch_sftp(destination, auth),
            "smb" => self.fetch_smb(destination, auth),
            _ => anyhow::bail!("unsupported remote scheme {}", self.url.scheme()),
        }
    }

    #[cfg(feature = "remote")]
    fn fetch_http(&self, destination: &Path, auth: &RemoteAuth) -> Result<()> {
        if self.webdav {
            let mut entries_seen = 0usize;
            return download_webdav(&self.url, destination, auth, 0, &mut entries_seen);
        }
        let mut url = self.url.clone();
        let (user, password) = self.credentials(auth);
        if !url.username().is_empty() {
            let _ = url.set_username("");
            let _ = url.set_password(None);
        }

        let agent = ureq::AgentBuilder::new().build();
        let mut request = agent.get(url.as_str());
        if let Some(user) = user {
            let credentials = format!("{}:{}", user, password.unwrap_or_default());
            let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
            request = request.set("Authorization", &format!("Basic {encoded}"));
        }
        let response = request
            .call()
            .with_context(|| format!("WebDAV/HTTP GET failed for {}", self.url))?;
        let mut reader = response.into_reader();
        copy_remote_to_file(&mut reader, destination, self.url.as_str())?;
        Ok(())
    }

    #[cfg(feature = "remote")]
    fn fetch_smb(&self, destination: &Path, auth: &RemoteAuth) -> Result<()> {
        let host = self
            .url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("SMB URL has no host"))?;
        let port = self.url.port().unwrap_or(445);
        let segments: Vec<&str> = self
            .url
            .path_segments()
            .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
            .unwrap_or_default();
        let (share, remote_path) = segments
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("SMB URL must include a share and a path"))?;
        if remote_path.is_empty() {
            anyhow::bail!("SMB URL must include a file or directory path after the share");
        }
        let remote_path = remote_path
            .iter()
            .map(|segment| percent_decode(segment))
            .collect::<Vec<_>>()
            .join("/");
        let (user, password) = self.credentials(auth);
        let user = user.unwrap_or_default();
        let password = password.unwrap_or_default();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let address = format!("{host}:{port}");
            let mut client = smb2::connect(&address, &user, &password)
                .await
                .map_err(|error| anyhow::anyhow!("SMB connection failed: {error}"))?;
            let mut tree = client
                .connect_share(share)
                .await
                .map_err(|error| anyhow::anyhow!("SMB share connect failed: {error}"))?;
            let info = client
                .stat(&mut tree, &remote_path)
                .await
                .map_err(|error| anyhow::anyhow!("SMB stat failed: {error}"))?;
            if info.is_directory {
                fs::create_dir_all(destination)?;
                let mut entries_seen = 0usize;
                download_smb_dir(
                    &mut client,
                    &mut tree,
                    &remote_path,
                    destination,
                    0,
                    &mut entries_seen,
                )
                .await?;
            } else {
                if info.size > MAX_REMOTE_FILE_BYTES {
                    anyhow::bail!(
                        "SMB file {remote_path} exceeds the {MAX_REMOTE_FILE_BYTES} byte limit"
                    );
                }
                let data = client
                    .read_file(&mut tree, &remote_path)
                    .await
                    .map_err(|error| anyhow::anyhow!("SMB read failed: {error}"))?;
                if data.len() as u64 > MAX_REMOTE_FILE_BYTES {
                    anyhow::bail!(
                        "SMB file {remote_path} exceeds the {MAX_REMOTE_FILE_BYTES} byte limit"
                    );
                }
                let mut output = fs::File::create(destination)?;
                output.write_all(&data)?;
            }
            client
                .disconnect_share(&tree)
                .await
                .map_err(|error| anyhow::anyhow!("SMB disconnect failed: {error}"))?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    #[cfg(feature = "remote")]
    fn fetch_sftp(&self, destination: &Path, auth: &RemoteAuth) -> Result<()> {
        let host = self
            .url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("SFTP URL has no host"))?;
        let port = self.url.port_or_known_default().unwrap_or(22);
        let (user, password) = self.credentials(auth);
        let user =
            user.ok_or_else(|| anyhow::anyhow!("SFTP requires a username (URL or --remote-user)"))?;
        let tcp = TcpStream::connect((host, port))
            .with_context(|| format!("cannot connect to SFTP {host}:{port}"))?;
        let mut session = ssh2::Session::new()?;
        session.set_tcp_stream(tcp);
        session.handshake()?;
        if let Some(path) = &auth.sftp_known_hosts {
            let mut known_hosts = session.known_hosts()?;
            known_hosts
                .read_file(path, ssh2::KnownHostFileKind::OpenSSH)
                .with_context(|| format!("cannot read SFTP known_hosts file {}", path.display()))?;
            let key = session
                .host_key()
                .map(|(key, _)| key)
                .ok_or_else(|| anyhow::anyhow!("SFTP server did not present a host key"))?;
            match known_hosts.check_port(host, port, key) {
                ssh2::CheckResult::Match => {}
                ssh2::CheckResult::NotFound => anyhow::bail!(
                    "SFTP host key for {host}:{port} is not present in {}; add it before connecting",
                    path.display()
                ),
                ssh2::CheckResult::Mismatch => {
                    anyhow::bail!("SFTP host key mismatch for {host}:{port}; refusing to connect")
                }
                ssh2::CheckResult::Failure => {
                    anyhow::bail!("SFTP known_hosts check failed for {host}:{port}")
                }
            }
        }
        if let Some(password) = password {
            session
                .userauth_password(&user, &password)
                .with_context(|| format!("SFTP password authentication failed for {user}"))?;
        } else {
            session
                .userauth_agent(&user)
                .with_context(|| format!("SFTP agent authentication failed for {user}"))?;
        }
        if !session.authenticated() {
            anyhow::bail!("SFTP authentication failed for {user}");
        }
        let sftp = session.sftp()?;
        let remote_path = PathBuf::from(percent_decode(self.url.path()));
        let stat = sftp
            .stat(&remote_path)
            .with_context(|| format!("cannot stat SFTP path {}", self.url.path()))?;
        if stat.is_dir() {
            fs::create_dir_all(destination)?;
            let mut entries_seen = 0usize;
            download_sftp_dir(&sftp, &remote_path, destination, 0, &mut entries_seen)?;
        } else {
            let remote = sftp
                .open(&remote_path)
                .with_context(|| format!("cannot open SFTP path {}", self.url.path()))?;
            copy_remote_to_file(remote, destination, self.url.path())?;
        }
        Ok(())
    }
}

#[cfg(feature = "remote")]
async fn download_smb_dir(
    client: &mut smb2::SmbClient,
    tree: &mut smb2::Tree,
    remote: &str,
    destination: &Path,
    depth: usize,
    entries_seen: &mut usize,
) -> Result<()> {
    if depth > 32 {
        anyhow::bail!("SMB directory recursion limit reached");
    }
    let entries = client
        .list_directory(tree, remote)
        .await
        .map_err(|error| anyhow::anyhow!("SMB directory listing failed for {remote}: {error}"))?;
    for entry in entries {
        *entries_seen += 1;
        if *entries_seen > MAX_REMOTE_DIR_ENTRIES {
            anyhow::bail!("SMB directory exceeds the {MAX_REMOTE_DIR_ENTRIES} entry limit");
        }
        if !safe_remote_name(&entry.name) || entry.is_link() {
            continue;
        }
        let child_remote = format!("{}/{}", remote.trim_end_matches('/'), entry.name);
        let child_local = destination.join(&entry.name);
        if entry.is_directory {
            fs::create_dir_all(&child_local)?;
            Box::pin(download_smb_dir(
                client,
                tree,
                &child_remote,
                &child_local,
                depth + 1,
                entries_seen,
            ))
            .await?;
        } else {
            if entry.size > MAX_REMOTE_FILE_BYTES {
                anyhow::bail!(
                    "SMB file {child_remote} exceeds the {MAX_REMOTE_FILE_BYTES} byte limit"
                );
            }
            let data = client
                .read_file(tree, &child_remote)
                .await
                .map_err(|error| anyhow::anyhow!("SMB read failed for {child_remote}: {error}"))?;
            if data.len() as u64 > MAX_REMOTE_FILE_BYTES {
                anyhow::bail!(
                    "SMB file {child_remote} exceeds the {MAX_REMOTE_FILE_BYTES} byte limit"
                );
            }
            let mut output = fs::File::create(&child_local)?;
            output.write_all(&data)?;
        }
    }
    Ok(())
}

/// Resolve a local path or download a remote URL into `temp_dir`.
/// Returns the local path and the display name (the original URL or path).
pub fn resolve_input(spec: &Path, temp_dir: &Path, auth: &RemoteAuth) -> Result<(PathBuf, String)> {
    let text = spec.to_string_lossy().into_owned();
    if let Some(remote) = RemoteSpec::parse(&text) {
        #[cfg(not(feature = "remote"))]
        {
            let _ = (temp_dir, auth, remote);
            anyhow::bail!(
                "remote input requires the `remote` feature (use the full build): {}",
                redact_credentials(&text)
            );
        }
        #[cfg(feature = "remote")]
        {
            // Give every input its own random directory so two URLs with the
            // same final path segment (or the same URL on both sides) cannot
            // overwrite each other in the shared temp directory.
            let root = tempfile::Builder::new()
                .prefix("input-")
                .tempdir_in(temp_dir)
                .context("could not create temporary directory for remote input")?
                .keep();
            let destination = root.join(remote.file_name());
            remote.fetch(&destination, auth).with_context(|| {
                format!("failed to fetch remote input {}", redact_credentials(&text))
            })?;
            Ok((destination, text))
        }
    } else {
        Ok((spec.to_path_buf(), text))
    }
}

#[cfg(feature = "remote")]
fn auth_header(url: &Url, auth: &RemoteAuth) -> (Url, Option<String>) {
    let mut clean_url = url.clone();
    let user = auth
        .user
        .clone()
        .or_else(|| (!clean_url.username().is_empty()).then(|| clean_url.username().to_string()));
    let password = auth
        .password
        .clone()
        .or_else(|| clean_url.password().map(str::to_string));
    if !clean_url.username().is_empty() {
        let _ = clean_url.set_username("");
        let _ = clean_url.set_password(None);
    }
    let header = user.map(|user| {
        let credentials = format!("{}:{}", user, password.unwrap_or_default());
        let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
        format!("Basic {encoded}")
    });
    (clean_url, header)
}

#[cfg(feature = "remote")]
fn get_http_file(url: &Url, destination: &Path, auth: &RemoteAuth) -> Result<()> {
    let (url, header) = auth_header(url, auth);
    let agent = ureq::AgentBuilder::new().build();
    let mut request = agent.get(url.as_str());
    if let Some(header) = header {
        request = request.set("Authorization", &header);
    }
    let response = request
        .call()
        .with_context(|| format!("HTTP GET failed for {url}"))?;
    let mut reader = response.into_reader();
    copy_remote_to_file(&mut reader, destination, url.as_str())?;
    Ok(())
}

#[cfg(feature = "remote")]
#[derive(Debug)]
struct WebDavEntry {
    url: Url,
    name: String,
    is_dir: bool,
}

#[cfg(feature = "remote")]
fn download_webdav(
    url: &Url,
    destination: &Path,
    auth: &RemoteAuth,
    depth: usize,
    entries_seen: &mut usize,
) -> Result<()> {
    if depth > 32 {
        anyhow::bail!("WebDAV directory recursion limit reached");
    }
    let Some(entries) = propfind(url, auth)? else {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        return get_http_file(url, destination, auth);
    };
    let base_path = url.path().trim_end_matches('/');
    let is_dir = entries
        .iter()
        .find(|entry| entry.url.path().trim_end_matches('/') == base_path)
        .map(|entry| entry.is_dir)
        .unwrap_or_else(|| !entries.is_empty() || url.path().ends_with('/'));
    if !is_dir {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        return get_http_file(url, destination, auth);
    }

    fs::create_dir_all(destination)?;
    for entry in entries {
        *entries_seen += 1;
        if *entries_seen > MAX_REMOTE_DIR_ENTRIES {
            anyhow::bail!("WebDAV directory exceeds the {MAX_REMOTE_DIR_ENTRIES} entry limit");
        }
        if entry.url.path().trim_end_matches('/') == base_path {
            continue;
        }
        if !safe_remote_name(&entry.name) {
            continue;
        }
        let target = destination.join(&entry.name);
        if entry.is_dir {
            download_webdav(&entry.url, &target, auth, depth + 1, entries_seen)?;
        } else {
            get_http_file(&entry.url, &target, auth)?;
        }
    }
    Ok(())
}

#[cfg(feature = "remote")]
fn propfind(url: &Url, auth: &RemoteAuth) -> Result<Option<Vec<WebDavEntry>>> {
    let (url, header) = auth_header(url, auth);
    let agent = ureq::AgentBuilder::new().build();
    let mut request = agent
        .request("PROPFIND", url.as_str())
        .set("Depth", "1")
        .set("Content-Type", "application/xml; charset=utf-8");
    if let Some(header) = header {
        request = request.set("Authorization", &header);
    }
    let body = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>"#;
    let response = match request.send_string(body) {
        Ok(response) => response,
        Err(ureq::Error::Status(404 | 405 | 501, _)) => return Ok(None),
        Err(error) => return Err(anyhow::anyhow!("WebDAV PROPFIND failed for {url}: {error}")),
    };
    if response.status() != 207 {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_WEBDAV_XML_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| anyhow::anyhow!("WebDAV response read failed: {error}"))?;
    if bytes.len() as u64 > MAX_WEBDAV_XML_BYTES {
        anyhow::bail!("WebDAV PROPFIND response exceeds the {MAX_WEBDAV_XML_BYTES} byte limit");
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    parse_webdav_entries(&body, &url).map(Some)
}

#[cfg(feature = "remote")]
fn parse_webdav_entries(body: &str, base: &Url) -> Result<Vec<WebDavEntry>> {
    let mut reader = quick_xml::Reader::from_str(body);
    reader.config_mut().trim_text(true);
    let mut entries = Vec::new();
    let mut in_response = false;
    let mut in_href = false;
    let mut href = String::new();
    let mut is_dir = false;

    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(event)) => match event.local_name().as_ref() {
                "response" => {
                    in_response = true;
                    href.clear();
                    is_dir = false;
                }
                "href" => in_href = true,
                "collection" => is_dir = true,
                _ => {}
            },
            Ok(quick_xml::events::Event::Empty(event)) => {
                if event.local_name().as_ref() == "collection" {
                    is_dir = true;
                }
            }
            Ok(quick_xml::events::Event::Text(event)) if in_href => {
                href.push_str(&event.xml_content(quick_xml::XmlVersion::Implicit1_0));
            }
            Ok(quick_xml::events::Event::End(event)) => match event.local_name().as_ref() {
                "href" => in_href = false,
                "response" if in_response => {
                    in_response = false;
                    let href = href.trim();
                    if href.is_empty() {
                        continue;
                    }
                    let Ok(entry_url) = base.join(href) else {
                        continue;
                    };
                    // Never follow a listing to another origin or outside the
                    // directory being listed; either could leak credentials or
                    // fetch unrelated files.
                    if entry_url.scheme() != base.scheme()
                        || entry_url.host_str() != base.host_str()
                        || entry_url.port_or_known_default() != base.port_or_known_default()
                    {
                        continue;
                    }
                    let base_path = base.path().trim_end_matches('/');
                    let entry_path = entry_url.path().trim_end_matches('/');
                    if entry_path != base_path && !entry_path.starts_with(&format!("{base_path}/"))
                    {
                        continue;
                    }
                    if entries.len() >= MAX_REMOTE_DIR_ENTRIES {
                        anyhow::bail!(
                            "WebDAV listing exceeds the {MAX_REMOTE_DIR_ENTRIES} entry limit"
                        );
                    }
                    let name = entry_url
                        .path_segments()
                        .and_then(|mut segments| {
                            segments
                                .rfind(|segment| !segment.is_empty())
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    entries.push(WebDavEntry {
                        url: entry_url,
                        name,
                        is_dir,
                    });
                }
                _ => {}
            },
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(anyhow::anyhow!("invalid WebDAV XML: {error}")),
        }
    }
    Ok(entries)
}

#[cfg(feature = "remote")]
const MAX_REMOTE_FILE_BYTES: u64 = 1024 * 1024 * 1024;
#[cfg(feature = "remote")]
const MAX_WEBDAV_XML_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(feature = "remote")]
const MAX_REMOTE_DIR_ENTRIES: usize = 100_000;

#[cfg(feature = "remote")]
fn copy_remote_to_file(mut remote: impl Read, destination: &Path, display: &str) -> Result<()> {
    let mut file = fs::File::create(destination)?;
    let copied = std::io::copy(
        &mut remote.by_ref().take(MAX_REMOTE_FILE_BYTES + 1),
        &mut file,
    )?;
    if copied > MAX_REMOTE_FILE_BYTES {
        drop(file);
        let _ = fs::remove_file(destination);
        anyhow::bail!("remote file {display} exceeds the {MAX_REMOTE_FILE_BYTES} byte limit");
    }
    file.flush()?;
    Ok(())
}

#[cfg(feature = "remote")]
fn download_sftp_dir(
    sftp: &ssh2::Sftp,
    remote: &Path,
    destination: &Path,
    depth: usize,
    entries_seen: &mut usize,
) -> Result<()> {
    if depth > 32 {
        anyhow::bail!("SFTP directory recursion limit reached");
    }
    for (path, stat) in sftp
        .readdir(remote)
        .with_context(|| format!("cannot list SFTP directory {}", remote.display()))?
    {
        *entries_seen += 1;
        if *entries_seen > MAX_REMOTE_DIR_ENTRIES {
            anyhow::bail!("SFTP directory exceeds the {MAX_REMOTE_DIR_ENTRIES} entry limit");
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !safe_remote_name(name) || stat.file_type().is_symlink() {
            continue;
        }
        let target = destination.join(name);
        if stat.is_dir() {
            fs::create_dir_all(&target)?;
            download_sftp_dir(sftp, &path, &target, depth + 1, entries_seen)?;
        } else {
            let remote_file = sftp
                .open(&path)
                .with_context(|| format!("cannot open SFTP file {}", path.display()))?;
            copy_remote_to_file(remote_file, &target, &path.display().to_string())?;
        }
    }
    Ok(())
}

#[cfg(feature = "remote")]
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(feature = "remote")]
fn safe_remote_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with(' ')
        || name.ends_with('.')
        || name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'
                )
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    let bytes = stem.as_bytes();
    !(bytes.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && (b'1'..=b'9').contains(&bytes[3]))
}

fn redact_credentials(text: &str) -> String {
    let Ok(mut url) = Url::parse(text) else {
        return text.to_string();
    };
    if url.username().is_empty() && url.password().is_none() {
        return text.to_string();
    }
    let _ = url.set_username("***");
    let _ = url.set_password(Some("***"));
    url.to_string()
}

pub fn is_remote(spec: &Path) -> bool {
    RemoteSpec::parse(&spec.to_string_lossy()).is_some()
}

#[cfg(all(test, feature = "remote"))]
#[path = "../tests/unit/remote.rs"]
mod tests;
