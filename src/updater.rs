use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError, NTSTATUS};
use windows_sys::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_ETAG, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpQueryOption, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OBJECT_LENGTH, BCRYPT_SHA256_ALGORITHM,
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptGetProperty, BCryptHashData, BCryptOpenAlgorithmProvider,
};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

use crate::tray::{post_balloon, post_relaunch};
use crate::win32::{from_wide, old_exe_path, os_to_wide, to_wide};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const RELEASES_HOST: &str = "api.github.com";
const RELEASES_PATH: &str = "/repos/En1gM-a/WirelessTaskBar/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/En1gM-a/WirelessTaskBar/releases/download/";
const ASSET_NAME: &str = "WirelessTaskBar.exe";
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;
const MAX_DOWNLOAD_BYTES: u64 = 150 * 1024 * 1024;
const CONNECT_TIMEOUT_MS: i32 = 10_000;
const RW_TIMEOUT_MS: i32 = 30_000;

static CHECKING: AtomicBool = AtomicBool::new(false);
static EXITING: AtomicBool = AtomicBool::new(false);
static SWAP_COMPLETED: AtomicBool = AtomicBool::new(false);
static SWAP_LOCK: Mutex<()> = Mutex::new(());
static ETAG_CACHE: Mutex<Option<String>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer(pub u32, pub u32, pub u32);

impl SemVer {
    pub fn parse(tag: &str) -> Option<Self> {
        let s = tag.strip_prefix('v').unwrap_or(tag);
        let mut parts = s.split('.');
        let major = parse_ascii_u32(parts.next()?)?;
        let minor = parse_ascii_u32(parts.next()?)?;
        let patch = parse_ascii_u32(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self(major, minor, patch))
    }
}

fn parse_ascii_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: SemVer,
    pub download_url: String,
    pub sha256: Option<String>,
}

struct JsonCursor<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, expected: u8) -> Option<()> {
        self.skip_ws();
        if self.peek()? == expected {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn read_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let mut val = 0u16;
        for &b in slice {
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return None,
            };
            val = (val << 4) | u16::from(d);
        }
        self.pos += 4;
        Some(val)
    }

    fn read_string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.peek()? != b'"' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let b = *self.bytes.get(self.pos)?;
            if b < 0x20 {
                return None;
            }
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.read_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                if let Some(low) = self.read_hex4() {
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let combined = 0x10000
                                            + (((u32::from(code) - 0xD800) << 10)
                                                | (u32::from(low) - 0xDC00));
                                        out.push(
                                            char::from_u32(combined)
                                                .unwrap_or(char::REPLACEMENT_CHARACTER),
                                        );
                                        continue;
                                    }
                                }
                                self.pos = saved;
                            }
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else {
                            out.push(char::from_u32(u32::from(code))?);
                        }
                    }
                    _ => return None,
                }
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let ch = self.src[self.pos..].chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
    }

    fn read_bool(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.bytes.get(self.pos..self.pos + 4) == Some(b"true") {
            self.pos += 4;
            Some(true)
        } else if self.bytes.get(self.pos..self.pos + 5) == Some(b"false") {
            self.pos += 5;
            Some(false)
        } else {
            None
        }
    }

    fn skip_null(&mut self) -> Option<()> {
        self.skip_ws();
        if self.bytes.get(self.pos..self.pos + 4) == Some(b"null") {
            self.pos += 4;
            Some(())
        } else {
            None
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        self.skip_ws();
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        Some(())
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_JSON_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => self.read_string().map(|_| ()),
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.read_string()?;
                    self.eat(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b't' | b'f' => self.read_bool().map(|_| ()),
            b'n' => self.skip_null(),
            b'-' | b'0'..=b'9' => self.skip_number(),
            _ => None,
        }
    }

    fn parse_object(
        &mut self,
        depth: usize,
        mut on_field: impl FnMut(&mut Self, &str) -> Option<()>,
    ) -> Option<()> {
        if depth > MAX_JSON_DEPTH {
            return None;
        }
        self.eat(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(());
        }
        loop {
            let key = self.read_string()?;
            self.eat(b':')?;
            on_field(self, &key)?;
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
}

fn parse_digest_value(cur: &mut JsonCursor<'_>, depth: usize) -> Option<Result<Option<String>, ()>> {
    cur.skip_ws();
    match cur.peek()? {
        b'n' => {
            cur.skip_null()?;
            Some(Ok(None))
        }
        b'"' => {
            let raw = cur.read_string()?;
            let parsed = raw
                .strip_prefix("sha256:")
                .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|hex| hex.to_ascii_lowercase());
            Some(match parsed {
                Some(hex) => Ok(Some(hex)),
                None => Err(()),
            })
        }
        _ => {
            cur.skip_value(depth)?;
            Some(Err(()))
        }
    }
}

pub fn parse_release_json(json: &str) -> Option<ReleaseInfo> {
    let mut cur = JsonCursor::new(json);
    let mut tag: Option<String> = None;
    let mut draft: Option<bool> = None;
    let mut prerelease: Option<bool> = None;
    let mut chosen: Option<(String, Option<String>)> = None;
    let mut invalid_target_digest = false;

    cur.parse_object(0, |c, key| match key {
        "tag_name" => {
            tag = Some(c.read_string()?);
            Some(())
        }
        "draft" => {
            draft = Some(c.read_bool()?);
            Some(())
        }
        "prerelease" => {
            prerelease = Some(c.read_bool()?);
            Some(())
        }
        "assets" => {
            c.eat(b'[')?;
            c.skip_ws();
            if c.peek() == Some(b']') {
                c.pos += 1;
                return Some(());
            }
            loop {
                let mut name: Option<String> = None;
                let mut url: Option<String> = None;
                let mut digest: Option<String> = None;
                let mut digest_bad = false;
                c.parse_object(2, |c2, akey| match akey {
                    "name" => {
                        name = Some(c2.read_string()?);
                        Some(())
                    }
                    "browser_download_url" => {
                        url = Some(c2.read_string()?);
                        Some(())
                    }
                    "digest" => {
                        match parse_digest_value(c2, 3)? {
                            Ok(val) => digest = val,
                            Err(()) => digest_bad = true,
                        }
                        Some(())
                    }
                    _ => c2.skip_value(3),
                })?;
                if name.as_deref() == Some(ASSET_NAME) {
                    if digest_bad {
                        invalid_target_digest = true;
                    } else if chosen.is_none() {
                        if let Some(u) = url.filter(|s| !s.is_empty()) {
                            chosen = Some((u, digest));
                        }
                    }
                }
                c.skip_ws();
                match c.peek()? {
                    b',' => c.pos += 1,
                    b']' => {
                        c.pos += 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }
        _ => c.skip_value(1),
    })?;

    cur.skip_ws();
    if cur.pos != cur.bytes.len() {
        return None;
    }
    if invalid_target_digest || draft.unwrap_or(false) || prerelease.unwrap_or(false) {
        return None;
    }
    let tag = tag?;
    let version = SemVer::parse(&tag)?;
    let (download_url, sha256) = chosen?;
    Some(ReleaseInfo {
        tag,
        version,
        download_url,
        sha256,
    })
}

struct ParsedHttpsUrl<'a> {
    host: &'a str,
    port: u16,
    path_and_query: Cow<'a, str>,
}

fn parse_https_url(url: &str) -> Option<ParsedHttpsUrl<'_>> {
    if url.bytes().any(|b| b <= 0x20 || b == 0x7F || b == b'\\') {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty()
        || !authority.is_ascii()
        || authority.contains('@')
        || authority.contains('[')
        || authority.contains(']')
    {
        return None;
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => {
            if h.is_empty()
                || p.is_empty()
                || p.contains(':')
                || !p.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            (h, p.parse::<u16>().ok()?)
        }
        None => (authority, INTERNET_DEFAULT_HTTPS_PORT),
    };
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return None;
    }
    if port != INTERNET_DEFAULT_HTTPS_PORT {
        return None;
    }

    let suffix = &rest[auth_end..];
    let no_frag = match suffix.find('#') {
        Some(idx) => &suffix[..idx],
        None => suffix,
    };
    let path_only = no_frag.split('?').next().unwrap_or("");
    if path_only.contains("/../")
        || path_only.ends_with("/..")
        || path_only.contains("/./")
        || path_only.ends_with("/.")
    {
        return None;
    }
    let path_and_query = if no_frag.is_empty() {
        Cow::Borrowed("/")
    } else if no_frag.starts_with('/') {
        Cow::Borrowed(no_frag)
    } else {
        Cow::Owned(format!("/{no_frag}"))
    };

    Some(ParsedHttpsUrl {
        host,
        port,
        path_and_query,
    })
}

pub fn validate_download_url(url: &str, allow_redirect_hosts: bool) -> bool {
    let Some(parsed) = parse_https_url(url) else {
        return false;
    };
    if allow_redirect_hosts {
        parsed.host.eq_ignore_ascii_case("github.com")
            || parsed
                .host
                .eq_ignore_ascii_case("objects.githubusercontent.com")
            || parsed
                .host
                .eq_ignore_ascii_case("release-assets.githubusercontent.com")
    } else {
        let Some(after_prefix) = url.strip_prefix(DOWNLOAD_PREFIX) else {
            return false;
        };
        let path_part = after_prefix.split(['?', '#']).next().unwrap_or("");
        !path_part.is_empty() && parsed.host == "github.com"
    }
}

struct AlgHandle(BCRYPT_ALG_HANDLE);

impl Drop for AlgHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
}

struct HashHandle(BCRYPT_HASH_HANDLE);

impl Drop for HashHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                BCryptDestroyHash(self.0);
            }
        }
    }
}

fn nt_ok(status: NTSTATUS) -> bool {
    status >= 0
}

pub struct Sha256Hasher {
    // Field order guarantees `BCryptDestroyHash` runs before `_obj` and `_alg` drop.
    hash: HashHandle,
    _obj: Vec<u8>,
    _alg: AlgHandle,
}

impl Sha256Hasher {
    pub fn new() -> Option<Self> {
        let mut alg_raw: BCRYPT_ALG_HANDLE = ptr::null_mut();
        let status = unsafe {
            BCryptOpenAlgorithmProvider(&mut alg_raw, BCRYPT_SHA256_ALGORITHM, ptr::null(), 0)
        };
        if !nt_ok(status) || alg_raw.is_null() {
            return None;
        }
        let alg = AlgHandle(alg_raw);

        let mut obj_len: u32 = 0;
        let mut res_len: u32 = 0;
        let status = unsafe {
            BCryptGetProperty(
                alg.0,
                BCRYPT_OBJECT_LENGTH,
                (&raw mut obj_len).cast::<u8>(),
                size_of::<u32>() as u32,
                &mut res_len,
                0,
            )
        };
        if !nt_ok(status) || obj_len == 0 {
            return None;
        }
        let mut obj = vec![0u8; obj_len as usize];

        let mut hash_raw: BCRYPT_HASH_HANDLE = ptr::null_mut();
        let status = unsafe {
            BCryptCreateHash(
                alg.0,
                &mut hash_raw,
                obj.as_mut_ptr(),
                obj_len,
                ptr::null(),
                0,
                0,
            )
        };
        if !nt_ok(status) || hash_raw.is_null() {
            return None;
        }

        Some(Self {
            hash: HashHandle(hash_raw),
            _obj: obj,
            _alg: alg,
        })
    }

    pub fn update(&mut self, data: &[u8]) -> bool {
        if data.is_empty() {
            return true;
        }
        for chunk in data.chunks(1 << 20) {
            let status =
                unsafe { BCryptHashData(self.hash.0, chunk.as_ptr(), chunk.len() as u32, 0) };
            if !nt_ok(status) {
                return false;
            }
        }
        true
    }

    pub fn finish(self) -> Option<String> {
        let mut digest = [0u8; 32];
        let status = unsafe { BCryptFinishHash(self.hash.0, digest.as_mut_ptr(), 32, 0) };
        if !nt_ok(status) {
            return None;
        }
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for b in digest {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
        Some(out)
    }
}

pub fn sha256_bytes(data: &[u8]) -> Option<String> {
    let mut hasher = Sha256Hasher::new()?;
    if !hasher.update(data) {
        return None;
    }
    hasher.finish()
}

pub fn swap_executable(current_exe: &Path, new_exe: &Path) -> io::Result<()> {
    let old_exe = old_exe_path(current_exe);

    match fs::remove_file(&old_exe) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let cur_w = os_to_wide(current_exe.as_os_str());
    let old_w = os_to_wide(old_exe.as_os_str());
    let new_w = os_to_wide(new_exe.as_os_str());

    if unsafe { MoveFileExW(cur_w.as_ptr(), old_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 {
        return Err(io::Error::last_os_error());
    }

    if unsafe { MoveFileExW(new_w.as_ptr(), cur_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 {
        let err = io::Error::last_os_error();
        unsafe {
            MoveFileExW(old_w.as_ptr(), cur_w.as_ptr(), MOVEFILE_REPLACE_EXISTING);
        }
        return Err(err);
    }

    Ok(())
}

pub fn rollback_executable(current_exe: &Path) -> io::Result<()> {
    let old_exe = old_exe_path(current_exe);
    let old_w = os_to_wide(old_exe.as_os_str());
    let cur_w = os_to_wide(current_exe.as_os_str());
    if unsafe { MoveFileExW(old_w.as_ptr(), cur_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct WinHttpRequest {
    // Field order guarantees child handles close before parent handles.
    request: WinHttpHandle,
    _connect: WinHttpHandle,
    _session: WinHttpHandle,
}

fn winhttp_open_get(
    host: &str,
    port: u16,
    object_path: &str,
    extra_headers: Option<&str>,
) -> io::Result<WinHttpRequest> {
    let agent_w = to_wide(&format!("WirelessTaskBar/{CURRENT_VERSION}"));
    let h_session = unsafe {
        WinHttpOpen(
            agent_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            ptr::null(),
            ptr::null(),
            0,
        )
    };
    if h_session.is_null() {
        return Err(io::Error::last_os_error());
    }
    let session = WinHttpHandle(h_session);
    if unsafe {
        WinHttpSetTimeouts(
            session.0,
            CONNECT_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            RW_TIMEOUT_MS,
            RW_TIMEOUT_MS,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let host_w = to_wide(host);
    let h_connect = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
    if h_connect.is_null() {
        return Err(io::Error::last_os_error());
    }
    let connect = WinHttpHandle(h_connect);

    let verb_w = to_wide("GET");
    let path_w = to_wide(object_path);
    let h_req = unsafe {
        WinHttpOpenRequest(
            connect.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if h_req.is_null() {
        return Err(io::Error::last_os_error());
    }
    let request = WinHttpHandle(h_req);

    let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    if unsafe {
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const policy).cast(),
            size_of::<u32>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    if let Some(headers) = extra_headers {
        let headers_w = to_wide(headers);
        if unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                headers_w.as_ptr(),
                (headers_w.len() - 1) as u32,
                WINHTTP_ADDREQ_FLAG_ADD,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }

    if unsafe { WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null(), 0, 0, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(WinHttpRequest {
        request,
        _connect: connect,
        _session: session,
    })
}

fn query_status_code(request: &WinHttpHandle) -> io::Result<u32> {
    let mut status: u32 = 0;
    let mut len: u32 = size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            ptr::null(),
            (&raw mut status).cast(),
            &mut len,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(status)
}

fn query_content_length(request: &WinHttpHandle) -> Option<u64> {
    let mut size: u64 = 0;
    let mut len: u32 = size_of::<u64>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            ptr::null(),
            (&raw mut size).cast(),
            &mut len,
            ptr::null_mut(),
        )
    };
    if ok != 0 { Some(size) } else { None }
}

fn is_valid_etag(s: &str) -> bool {
    !s.is_empty() && !s.bytes().any(|b| b < 0x20 || b == 0x7F)
}

fn is_expected_api_url(url: &str) -> bool {
    parse_https_url(url).is_some_and(|u| u.host.eq_ignore_ascii_case(RELEASES_HOST))
}

fn query_etag(request: &WinHttpHandle) -> Option<String> {
    let mut bytes: u32 = 0;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_ETAG,
            ptr::null(),
            ptr::null_mut(),
            &mut bytes,
            ptr::null_mut(),
        )
    };
    if ok != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || bytes == 0 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut read_bytes = (buf.len() * 2) as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_ETAG,
            ptr::null(),
            buf.as_mut_ptr().cast(),
            &mut read_bytes,
            ptr::null_mut(),
        )
    } == 0
    {
        return None;
    }
    let units = (read_bytes as usize / 2).min(buf.len());
    let etag = from_wide(&buf[..units]);
    is_valid_etag(&etag).then_some(etag)
}

fn query_final_url(request: &WinHttpHandle) -> io::Result<String> {
    let mut bytes: u32 = 0;
    let ok = unsafe { WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, ptr::null_mut(), &mut bytes) };
    if ok != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut read_bytes = (buf.len() * 2) as u32;
    if unsafe {
        WinHttpQueryOption(
            request.0,
            WINHTTP_OPTION_URL,
            buf.as_mut_ptr().cast(),
            &mut read_bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let units = (read_bytes as usize / 2).min(buf.len());
    Ok(from_wide(&buf[..units]))
}

struct WinHttpReader<'a>(&'a WinHttpHandle);

impl Read for WinHttpReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min(u32::MAX as usize) as u32;
        let mut read: u32 = 0;
        if unsafe { WinHttpReadData(self.0.0, buf.as_mut_ptr().cast(), len, &mut read) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(read as usize)
    }
}

fn read_response_bytes(request: &WinHttpHandle, limit: usize) -> io::Result<Vec<u8>> {
    let mut reader = WinHttpReader(request);
    let mut out = Vec::new();
    let mut chunk = [0u8; 16_384];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if out.len().saturating_add(n) > limit {
            return Err(io::Error::other("response exceeds size limit"));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

enum ReleaseFetch {
    UpToDate,
    Release {
        info: ReleaseInfo,
        etag: Option<String>,
    },
}

fn winhttp_get_release() -> io::Result<ReleaseFetch> {
    let mut headers = String::from("Accept: application/vnd.github+json\r\n");
    if let Ok(guard) = ETAG_CACHE.lock() {
        if let Some(etag) = guard.as_deref() {
            if is_valid_etag(etag) {
                headers.push_str("If-None-Match: ");
                headers.push_str(etag);
                headers.push_str("\r\n");
            }
        }
    }

    let http = winhttp_open_get(
        RELEASES_HOST,
        INTERNET_DEFAULT_HTTPS_PORT,
        RELEASES_PATH,
        Some(&headers),
    )?;
    let request = &http.request;

    let final_url = query_final_url(request)?;
    if !is_expected_api_url(&final_url) {
        return Err(io::Error::other("unexpected API redirect host"));
    }

    let status = query_status_code(request)?;
    if status == 304 {
        return Ok(ReleaseFetch::UpToDate);
    }
    if status != 200 {
        return Err(io::Error::other(format!("unexpected HTTP status {status}")));
    }

    let etag = query_etag(request);
    let body = read_response_bytes(request, MAX_JSON_BYTES)?;
    let text = String::from_utf8(body).map_err(|_| io::Error::other("invalid UTF-8 response"))?;
    let info = parse_release_json(&text)
        .ok_or_else(|| io::Error::other("failed to parse release JSON"))?;
    Ok(ReleaseFetch::Release { info, etag })
}

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn verify_stream_to_file<R: Read>(
    reader: &mut R,
    dest: &Path,
    expected_sha256: Option<&str>,
    max_bytes: u64,
) -> io::Result<()> {
    let mut hasher =
        Sha256Hasher::new().ok_or_else(|| io::Error::other("BCrypt SHA-256 init failed"))?;
    let mut temp_guard = TempFileGuard::new(dest.to_path_buf());

    {
        let mut file = File::create(dest)?;
        let mut buf = [0u8; 65_536];
        let mut total: u64 = 0;
        let mut header = [0u8; 2];
        let mut header_len: usize = 0;

        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            total = total
                .checked_add(n as u64)
                .ok_or_else(|| io::Error::other("download size overflow"))?;
            if total > max_bytes {
                return Err(io::Error::other("download exceeds size cap"));
            }

            let chunk = &buf[..n];
            if header_len < 2 {
                let take = (2 - header_len).min(chunk.len());
                header[header_len..header_len + take].copy_from_slice(&chunk[..take]);
                header_len += take;
                if header_len == 2 && &header != b"MZ" {
                    return Err(io::Error::other("downloaded payload is not a PE binary"));
                }
            }

            if !hasher.update(chunk) {
                return Err(io::Error::other("BCrypt hash update failed"));
            }
            file.write_all(chunk)?;
        }

        if header_len < 2 || &header != b"MZ" {
            return Err(io::Error::other("downloaded payload is truncated"));
        }
        file.flush()?;
    }

    let actual_sha = hasher
        .finish()
        .ok_or_else(|| io::Error::other("BCrypt hash finish failed"))?;
    if let Some(expected) = expected_sha256 {
        if actual_sha != expected {
            return Err(io::Error::other("downloaded payload SHA-256 mismatch"));
        }
    }

    temp_guard.disarm();
    Ok(())
}

fn winhttp_download_to_file(
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
) -> io::Result<()> {
    if !validate_download_url(url, false) {
        return Err(io::Error::other("disallowed download URL"));
    }
    let parsed = parse_https_url(url).ok_or_else(|| io::Error::other("invalid download URL"))?;

    let http = winhttp_open_get(parsed.host, parsed.port, &parsed.path_and_query, None)?;
    let request = &http.request;

    let status = query_status_code(request)?;
    if status != 200 {
        return Err(io::Error::other(format!("unexpected download HTTP status {status}")));
    }

    let final_url = query_final_url(request)?;
    if !validate_download_url(&final_url, true) {
        return Err(io::Error::other("disallowed redirected download URL"));
    }

    if let Some(cl) = query_content_length(request) {
        if cl > MAX_DOWNLOAD_BYTES {
            return Err(io::Error::other("download exceeds content-length cap"));
        }
    }

    let mut reader = WinHttpReader(request);
    verify_stream_to_file(&mut reader, dest, expected_sha256, MAX_DOWNLOAD_BYTES)
}

enum UpdateOutcome {
    UpToDate,
    Updated,
    AbortedForExit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwapGateOutcome {
    Swapped,
    AbortedForExit,
}

fn try_gated_swap(
    exiting: &AtomicBool,
    swap_completed: &AtomicBool,
    swap_lock: &Mutex<()>,
    swap: impl FnOnce() -> io::Result<()>,
) -> io::Result<SwapGateOutcome> {
    let _guard = swap_lock.lock().unwrap_or_else(|e| e.into_inner());
    if exiting.load(Ordering::Acquire) {
        return Ok(SwapGateOutcome::AbortedForExit);
    }
    swap()?;
    swap_completed.store(true, Ordering::Release);
    Ok(SwapGateOutcome::Swapped)
}

fn finish_for_exit_with(
    exiting: &AtomicBool,
    swap_completed: &AtomicBool,
    swap_lock: &Mutex<()>,
) -> bool {
    exiting.store(true, Ordering::Release);
    let _guard = swap_lock.lock().unwrap_or_else(|e| e.into_inner());
    swap_completed.load(Ordering::Acquire)
}

pub fn finish_for_exit() -> bool {
    finish_for_exit_with(&EXITING, &SWAP_COMPLETED, &SWAP_LOCK)
}

fn check_and_apply_update() -> io::Result<UpdateOutcome> {
    let current_ver = SemVer::parse(CURRENT_VERSION)
        .ok_or_else(|| io::Error::other("invalid current version"))?;

    let (info, etag) = match winhttp_get_release()? {
        ReleaseFetch::UpToDate => return Ok(UpdateOutcome::UpToDate),
        ReleaseFetch::Release { info, etag } => (info, etag),
    };

    if info.version <= current_ver {
        if let Some(tag) = etag {
            if let Ok(mut guard) = ETAG_CACHE.lock() {
                *guard = Some(tag);
            }
        }
        return Ok(UpdateOutcome::UpToDate);
    }

    let current_exe = std::env::current_exe()?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| io::Error::other("missing executable directory"))?;
    let new_exe = exe_dir.join("WirelessTaskBar.exe.new");

    let mut new_guard = TempFileGuard::new(new_exe.clone());
    winhttp_download_to_file(&info.download_url, &new_exe, info.sha256.as_deref())?;
    match try_gated_swap(&EXITING, &SWAP_COMPLETED, &SWAP_LOCK, || {
        swap_executable(&current_exe, &new_exe)
    })? {
        SwapGateOutcome::Swapped => {
            new_guard.disarm();
            Ok(UpdateOutcome::Updated)
        }
        SwapGateOutcome::AbortedForExit => Ok(UpdateOutcome::AbortedForExit),
    }
}

struct CheckingGuard<'a>(&'a AtomicBool);

impl Drop for CheckingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn run_update_check(manual: bool, hwnd: isize) {
    match check_and_apply_update() {
        Ok(UpdateOutcome::Updated) => post_relaunch(hwnd),
        Ok(UpdateOutcome::AbortedForExit) => {}
        Ok(UpdateOutcome::UpToDate) => {
            if manual {
                post_balloon(
                    hwnd,
                    "WirelessTaskBar".into(),
                    format!("Already up to date (v{CURRENT_VERSION})."),
                );
            }
        }
        Err(_) => {
            if manual {
                post_balloon(
                    hwnd,
                    "WirelessTaskBar".into(),
                    "Update check failed.".into(),
                );
            }
        }
    }
}

fn try_claim_update_check(
    checking: &AtomicBool,
    manual: bool,
    on_busy: impl FnOnce(&str),
) -> bool {
    if checking
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if manual {
            on_busy("Update check already in progress.");
        }
        return false;
    }
    true
}

pub fn spawn_update_check(manual: bool, hwnd: isize) {
    if !try_claim_update_check(&CHECKING, manual, |msg| {
        post_balloon(hwnd, "WirelessTaskBar".into(), msg.into());
    }) {
        return;
    }
    let guard = CheckingGuard(&CHECKING);
    if std::thread::Builder::new()
        .name("updater".into())
        .spawn(move || {
            let _guard = guard;
            run_update_check(manual, hwnd);
        })
        .is_err()
        && manual
    {
        post_balloon(
            hwnd,
            "WirelessTaskBar".into(),
            "Update check failed.".into(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static TEST_DIR_SEQ: AtomicU32 = AtomicU32::new(1);

    fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), seq))
    }

    #[test]
    fn semver_parses_strict_and_rejects_prerelease() {
        assert_eq!(SemVer::parse("v2.0.1"), Some(SemVer(2, 0, 1)));
        assert_eq!(SemVer::parse("1.0.3"), Some(SemVer(1, 0, 3)));
        assert!(SemVer::parse("v2.0.0").unwrap() > SemVer::parse("v1.0.3").unwrap());
        assert_eq!(SemVer::parse("v2.1.0-beta.1"), None);
        assert_eq!(SemVer::parse("v2.1"), None);
        assert_eq!(SemVer::parse("not-a-ver"), None);
    }

    #[test]
    fn semver_rejects_malformed_and_overflow_tags() {
        assert_eq!(SemVer::parse(""), None);
        assert_eq!(SemVer::parse("v"), None);
        assert_eq!(SemVer::parse("v1.2.3.4"), None);
        assert_eq!(SemVer::parse("v1.2.3+build1"), None);
        assert_eq!(SemVer::parse("v1..3"), None);
        assert_eq!(SemVer::parse("v1.2. 3"), None);
        assert_eq!(SemVer::parse("V1.2.3"), None);
        assert_eq!(SemVer::parse("v99999999999999.0.0"), None);
        assert!(SemVer::parse("v2.0.0").unwrap() == SemVer::parse("2.0.0").unwrap());
    }

    #[test]
    fn parse_release_json_handles_real_and_adversarial_payloads() {
        // Real shape with escaped quotes in body + non-first matching asset + digest
        let json = r#"{
            "tag_name": "v2.0.1",
            "draft": false,
            "prerelease": false,
            "body": "Fixes \"tag_name\": \"v9.9.9\" and \"WirelessTaskBar.exe\" mentions",
            "assets": [
                {"name": "notes.txt", "browser_download_url": "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/notes.txt"},
                {"name": "WirelessTaskBar.exe", "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "browser_download_url": "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe"}
            ]
        }"#;
        let info = parse_release_json(json).expect("valid release");
        assert_eq!(info.version, SemVer(2, 0, 1));
        assert!(info.download_url.ends_with("/WirelessTaskBar.exe"));
        assert_eq!(
            info.sha256.as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );

        // Draft and prerelease must return None
        assert!(parse_release_json(&json.replace("\"draft\": false", "\"draft\": true")).is_none());
        assert!(
            parse_release_json(&json.replace("\"prerelease\": false", "\"prerelease\": true"))
                .is_none()
        );
        // Missing digest is allowed (Option::None)
        let no_digest = r#"{"tag_name":"v2.0.2","draft":false,"prerelease":false,"assets":[{"name":"WirelessTaskBar.exe","browser_download_url":"https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.2/WirelessTaskBar.exe"}]}"#;
        assert_eq!(parse_release_json(no_digest).unwrap().sha256, None);
    }

    #[test]
    fn parse_release_json_handles_key_order_escapes_digest_and_depth_limit() {
        // draft/prerelease/tag_name after assets must still be respected; surrogate pairs in body; null digest
        let reordered = r#"{
            "body": "Emoji \uD83D\uDD0B \\\\ \"assets\": [{\"name\":\"WirelessTaskBar.exe\"}]",
            "assets": [
                {
                    "browser_download_url": "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.1.0/WirelessTaskBar.exe",
                    "digest": null,
                    "name": "WirelessTaskBar.exe"
                }
            ],
            "prerelease": false,
            "draft": true,
            "tag_name": "v2.1.0"
        }"#;
        assert!(parse_release_json(reordered).is_none());
        let ok_reordered = reordered.replace("\"draft\": true", "\"draft\": false");
        let info = parse_release_json(&ok_reordered).expect("valid reordered release");
        assert_eq!(info.tag, "v2.1.0");
        assert_eq!(info.version, SemVer(2, 1, 0));
        assert_eq!(info.sha256, None);

        // Uppercase SHA-256 hex digest is normalized to lowercase
        let upper_digest = r#"{
            "tag_name": "v2.1.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "WirelessTaskBar.exe",
                "digest": "sha256:0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
                "browser_download_url": "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.1.0/WirelessTaskBar.exe"
            }]
        }"#;
        assert_eq!(
            parse_release_json(upper_digest)
                .unwrap()
                .sha256
                .as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );

        // Malformed digest string must reject rather than silently downgrading to None
        let bad_digest_short = upper_digest.replace(
            "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
            "01234",
        );
        assert!(parse_release_json(&bad_digest_short).is_none());
        let bad_digest_algo = upper_digest.replace(
            "sha256:0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
            "md5:0123456789abcdef0123456789abcdef",
        );
        assert!(parse_release_json(&bad_digest_algo).is_none());

        // Deeply nested JSON must fail gracefully without stack overflow
        let deep = format!(
            "{{\"extra\":{}0{},\"tag_name\":\"v2.1.0\",\"draft\":false,\"prerelease\":false,\"assets\":[]}}",
            "[".repeat(200),
            "]".repeat(200)
        );
        assert!(parse_release_json(&deep).is_none());

        // Trailing non-whitespace garbage must fail
        let trailing = format!("{ok_reordered} garbage");
        assert!(parse_release_json(&trailing).is_none());
    }

    #[test]
    fn validate_download_url_enforces_https_and_github_hosts() {
        assert!(validate_download_url(
            "https://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
            false
        ));
        assert!(!validate_download_url(
            "http://github.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
            false
        ));
        assert!(!validate_download_url("https://evil.com/WirelessTaskBar.exe", false));
        assert!(validate_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            true
        ));
        assert!(validate_download_url(
            "https://release-assets.githubusercontent.com/abc",
            true
        ));
        assert!(!validate_download_url(
            "https://objects.githubusercontent.com.evil.com/abc",
            true
        ));
    }

    #[test]
    fn validate_download_url_rejects_userinfo_ports_traversal_and_spoofs() {
        // Userinfo @ spoofing
        assert!(!validate_download_url(
            "https://github.com@evil.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
            true
        ));
        assert!(!validate_download_url(
            "https://user:pass@objects.githubusercontent.com/abc",
            true
        ));
        // Non-443 ports or malformed port
        assert!(!validate_download_url(
            "https://objects.githubusercontent.com:8443/abc",
            true
        ));
        assert!(!validate_download_url(
            "https://objects.githubusercontent.com:80/abc",
            true
        ));
        assert!(!validate_download_url(
            "https://objects.githubusercontent.com:/abc",
            true
        ));
        assert!(validate_download_url(
            "https://objects.githubusercontent.com:443/abc?token=1",
            true
        ));
        // Wrong repo for initial URL
        assert!(!validate_download_url(
            "https://github.com/OtherUser/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
            false
        ));
        // Prefix-only without file path
        assert!(!validate_download_url(
            "https://github.com/En1gM-a/WirelessTaskBar/releases/download/",
            false
        ));
        // Backslashes, whitespace, control characters, trailing dot
        assert!(!validate_download_url(
            r"https://github.com\evil.com/En1gM-a/WirelessTaskBar/releases/download/v2.0.1/WirelessTaskBar.exe",
            true
        ));
        assert!(!validate_download_url("https://github.com./abc", true));
        assert!(!validate_download_url("https://github.com/abc def", true));
        assert!(!validate_download_url(
            "https://github.com/En1gM-a/WirelessTaskBar/releases/download/../other/WirelessTaskBar.exe",
            false
        ));
        // Query/fragment right after valid host must still validate host properly
        assert!(validate_download_url("https://github.com?ok=1", true));
        assert!(!validate_download_url("https://evil.com?github.com", true));
        assert!(!validate_download_url("https://evil.com#github.com", true));
    }

    #[test]
    fn bcrypt_sha256_matches_known_vector() {
        assert_eq!(
            sha256_bytes(b"abc").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn bcrypt_sha256_streaming_and_empty_match_vectors() {
        assert_eq!(
            sha256_bytes(b"").as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );

        let mut hasher = Sha256Hasher::new().expect("hasher");
        assert!(hasher.update(b"a"));
        assert!(hasher.update(b""));
        assert!(hasher.update(b"bc"));
        assert_eq!(
            hasher.finish().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn swap_executable_swaps_and_rolls_back_on_missing_new() {
        let dir = std::env::temp_dir().join(format!("wtb_swap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("WirelessTaskBar.exe");
        let new = dir.join("WirelessTaskBar.exe.new");
        std::fs::write(&cur, b"MZold").unwrap();

        // Missing new file must fail AND restore original cur
        assert!(swap_executable(&cur, &new).is_err());
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZold");

        // Valid new file replaces cur and leaves .old
        std::fs::write(&new, b"MZnew").unwrap();
        swap_executable(&cur, &new).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZnew");
        assert_eq!(
            std::fs::read(dir.join("WirelessTaskBar.exe.old")).unwrap(),
            b"MZold"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_executable_replaces_stale_old_and_cleans_correctly() {
        let dir = unique_temp_dir("wtb_swap_stale_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("WirelessTaskBar.exe");
        let new = dir.join("WirelessTaskBar.exe.new");
        let old = dir.join("WirelessTaskBar.exe.old");
        std::fs::write(&old, b"MZancient").unwrap();
        std::fs::write(&cur, b"MZcur").unwrap();
        std::fs::write(&new, b"MZnext").unwrap();

        swap_executable(&cur, &new).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZnext");
        assert_eq!(std::fs::read(&old).unwrap(), b"MZcur");
        assert!(!new.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checking_guard_resets_flag_even_on_unwind() {
        let flag = AtomicBool::new(false);
        assert!(flag
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok());
        {
            let _guard = CheckingGuard(&flag);
            assert!(flag.load(Ordering::Acquire));
        }
        assert!(!flag.load(Ordering::Acquire));

        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            flag.store(true, Ordering::Release);
            let _guard = CheckingGuard(&flag);
            panic!("simulated panic");
        }));
        assert!(res.is_err());
        assert!(!flag.load(Ordering::Acquire));
    }

    #[test]
    fn rollback_executable_restores_old_over_current() {
        let dir = unique_temp_dir("wtb_rollback_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("WirelessTaskBar.exe");
        let old = dir.join("WirelessTaskBar.exe.old");
        std::fs::write(&cur, b"MZbroken_new").unwrap();
        std::fs::write(&old, b"MZworking_old").unwrap();

        rollback_executable(&cur).expect("rollback succeeds");
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZworking_old");
        assert!(!old.exists());

        // Missing .old must return an error rather than panicking
        assert!(rollback_executable(&cur).is_err());
        assert_eq!(std::fs::read(&cur).unwrap(), b"MZworking_old");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn etag_validation_rejects_empty_and_ascii_control_bytes() {
        assert!(is_valid_etag("\"abc123\""));
        assert!(is_valid_etag("W/\"etag-v1\""));
        assert!(!is_valid_etag(""));
        assert!(!is_valid_etag("\"abc\"\r\nX-Evil: 1"));
        assert!(!is_valid_etag("\"abc\"\0def"));
        assert!(!is_valid_etag("\"abc\"\tdef"));
        assert!(!is_valid_etag("\"abc\"\x1fdef"));
        assert!(!is_valid_etag("\"abc\"\x7fdef"));
    }

    #[test]
    fn api_final_url_check_requires_https_and_releases_host() {
        assert!(is_expected_api_url(
            "https://api.github.com/repos/En1gM-a/WirelessTaskBar/releases/latest"
        ));
        assert!(is_expected_api_url(
            "https://API.GITHUB.COM:443/repos/En1gM-a/WirelessTaskBar/releases/latest"
        ));
        assert!(!is_expected_api_url(
            "http://api.github.com/repos/En1gM-a/WirelessTaskBar/releases/latest"
        ));
        assert!(!is_expected_api_url("https://evil.com/releases/latest"));
        assert!(!is_expected_api_url(
            "https://api.github.com@evil.com/releases/latest"
        ));
    }

    #[test]
    fn try_claim_update_check_reports_busy_only_for_manual_clicks() {
        let busy = AtomicBool::new(true);
        let mut msg: Option<String> = None;
        assert!(!try_claim_update_check(&busy, false, |s| {
            msg = Some(s.into());
        }));
        assert_eq!(msg, None);

        assert!(!try_claim_update_check(&busy, true, |s| {
            msg = Some(s.into());
        }));
        assert_eq!(msg.as_deref(), Some("Update check already in progress."));

        let idle = AtomicBool::new(false);
        let mut idle_msg: Option<String> = None;
        assert!(try_claim_update_check(&idle, true, |s| {
            idle_msg = Some(s.into());
        }));
        assert!(idle.load(Ordering::Acquire));
        assert_eq!(idle_msg, None);
    }

    #[test]
    fn exit_gate_skips_swap_when_exiting_and_waits_for_inflight_swap() {
        let exiting = AtomicBool::new(true);
        let swap_completed = AtomicBool::new(false);
        let swap_lock = Mutex::new(());
        let mut called = false;

        let res = try_gated_swap(&exiting, &swap_completed, &swap_lock, || {
            called = true;
            Ok(())
        })
        .unwrap();
        assert_eq!(res, SwapGateOutcome::AbortedForExit);
        assert!(!called);
        assert!(!swap_completed.load(Ordering::Acquire));
        assert!(!finish_for_exit_with(&exiting, &swap_completed, &swap_lock));

        // When not exiting and swap fails, swap_completed stays false.
        let exiting_ok = AtomicBool::new(false);
        let completed_fail = AtomicBool::new(false);
        let lock_fail = Mutex::new(());
        assert!(
            try_gated_swap(&exiting_ok, &completed_fail, &lock_fail, || {
                Err(io::Error::other("rename failed"))
            })
            .is_err()
        );
        assert!(!completed_fail.load(Ordering::Acquire));

        // Simulate in-flight swap while finish_for_exit_with waits on the lock.
        use std::sync::Arc;
        use std::sync::mpsc;
        let exiting_race = Arc::new(AtomicBool::new(false));
        let completed_race = Arc::new(AtomicBool::new(false));
        let lock_race = Arc::new(Mutex::new(()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (proceed_tx, proceed_rx) = mpsc::channel();

        let e_bg = Arc::clone(&exiting_race);
        let c_bg = Arc::clone(&completed_race);
        let l_bg = Arc::clone(&lock_race);
        let t = std::thread::spawn(move || {
            try_gated_swap(&e_bg, &c_bg, &l_bg, || {
                entered_tx.send(()).unwrap();
                proceed_rx.recv().unwrap();
                Ok(())
            })
            .unwrap()
        });

        entered_rx.recv().unwrap();
        let e_exit = Arc::clone(&exiting_race);
        let c_exit = Arc::clone(&completed_race);
        let l_exit = Arc::clone(&lock_race);
        let exit_thread =
            std::thread::spawn(move || finish_for_exit_with(&e_exit, &c_exit, &l_exit));

        // Give exit_thread a moment to set EXITING and block on SWAP_LOCK, then let swap finish.
        std::thread::sleep(std::time::Duration::from_millis(20));
        proceed_tx.send(()).unwrap();

        assert_eq!(t.join().unwrap(), SwapGateOutcome::Swapped);
        assert!(exit_thread.join().unwrap());
    }

    #[test]
    fn verify_stream_to_file_enforces_all_trust_boundaries() {
        let dir = unique_temp_dir("wtb_verify_stream_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("WirelessTaskBar.exe.new");

        // (a) Valid MZ + matching SHA-256 succeeds and keeps the file
        let valid_payload = b"MZvalid_pe_payload_bytes";
        let valid_sha = sha256_bytes(valid_payload).expect("sha256");
        let mut cursor = io::Cursor::new(valid_payload);
        verify_stream_to_file(&mut cursor, &dest, Some(&valid_sha), 1024).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), valid_payload);
        std::fs::remove_file(&dest).unwrap();

        // (b) Bad magic header (PK...) fails and deletes .new
        let bad_magic = b"PK\x03\x04not_an_exe";
        let bad_magic_sha = sha256_bytes(bad_magic).expect("sha256");
        let mut cursor = io::Cursor::new(bad_magic);
        assert!(verify_stream_to_file(&mut cursor, &dest, Some(&bad_magic_sha), 1024).is_err());
        assert!(!dest.exists());

        // (c) Truncated (< 2 bytes) fails and deletes .new
        for truncated in [&b""[..], &b"M"[..]] {
            let mut cursor = io::Cursor::new(truncated);
            assert!(verify_stream_to_file(&mut cursor, &dest, None, 1024).is_err());
            assert!(!dest.exists());
        }

        // (d) Stream exceeding max_bytes fails and deletes .new
        let mut cursor = io::Cursor::new(valid_payload);
        let too_small_cap = (valid_payload.len() - 1) as u64;
        assert!(
            verify_stream_to_file(&mut cursor, &dest, Some(&valid_sha), too_small_cap).is_err()
        );
        assert!(!dest.exists());

        // (e) SHA-256 mismatch fails and deletes .new
        let wrong_sha = "0".repeat(64);
        let mut cursor = io::Cursor::new(valid_payload);
        assert!(verify_stream_to_file(&mut cursor, &dest, Some(&wrong_sha), 1024).is_err());
        assert!(!dest.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
