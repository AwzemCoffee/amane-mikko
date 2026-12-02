use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const FILE_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

const FILTER_TYPE_GLOB: u32 = 0;
const FILTER_TYPE_MIME: u32 = 1;

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Single match rule inside a [`FileFilter`] (`org.freedesktop.portal.FileChooser` `a(sa(us))`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileFilterRule {
    Glob(String),
    Mime(String),
}

impl FileFilterRule {
    fn to_portal_pair(&self) -> (u32, String) {
        match self {
            Self::Glob(pat) => (FILTER_TYPE_GLOB, pat.clone()),
            Self::Mime(mime) => (FILTER_TYPE_MIME, mime.clone()),
        }
    }
}

/// Named file filter displayed in the native desktop file chooser dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    pub label: String,
    pub rules: Vec<FileFilterRule>,
}

impl FileFilter {
    pub fn new(label: impl Into<String>, rules: Vec<FileFilterRule>) -> Self {
        Self {
            label: label.into(),
            rules,
        }
    }
}

/// Request specification for `org.freedesktop.portal.FileChooser.OpenFile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChooserRequest {
    pub title: String,
    pub accept_label: Option<String>,
    pub directory: bool,
    pub multiple: bool,
    pub current_folder: Option<PathBuf>,
    pub filters: Vec<FileFilter>,
}

impl FileChooserRequest {
    pub fn open_file(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            accept_label: None,
            directory: false,
            multiple: false,
            current_folder: None,
            filters: Vec::new(),
        }
    }

    pub fn open_directories(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            accept_label: None,
            directory: true,
            multiple: true,
            current_folder: None,
            filters: Vec::new(),
        }
    }

    pub fn accept_label(mut self, label: impl Into<String>) -> Self {
        self.accept_label = Some(label.into());
        self
    }

    pub fn multiple(mut self, multiple: bool) -> Self {
        self.multiple = multiple;
        self
    }

    pub fn current_folder(mut self, folder: impl Into<PathBuf>) -> Self {
        self.current_folder = Some(folder.into());
        self
    }

    pub fn filter(mut self, filter: FileFilter) -> Self {
        self.filters.push(filter);
        self
    }
}

/// Outcome of a completed `org.freedesktop.portal.FileChooser` interaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChooserOutcome {
    Selected(Vec<PathBuf>),
    Cancelled,
}

/// Errors produced when communicating with `xdg-desktop-portal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChooserError {
    BusUnavailable(String),
    PortalCallFailed(String),
    UnexpectedResponse(String),
}

impl std::fmt::Display for FileChooserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BusUnavailable(msg) => write!(f, "session D-Bus unavailable: {msg}"),
            Self::PortalCallFailed(msg) => write!(f, "file chooser portal call failed: {msg}"),
            Self::UnexpectedResponse(msg) => write!(f, "unexpected portal response: {msg}"),
        }
    }
}

impl std::error::Error for FileChooserError {}

/// Blocking client for the freedesktop `org.freedesktop.portal.FileChooser` D-Bus portal.
///
/// Invoke [`FileChooser::open`] from a background thread so the Wayland UI loop never stalls
/// while the user interacts with the system's native file chooser dialog.
pub struct FileChooser;

impl FileChooser {
    pub fn open(request: &FileChooserRequest) -> Result<FileChooserOutcome, FileChooserError> {
        let conn = Connection::session()
            .map_err(|err| FileChooserError::BusUnavailable(err.to_string()))?;

        let unique_name = conn
            .unique_name()
            .ok_or_else(|| FileChooserError::BusUnavailable(String::from("missing unique name")))?;
        let token = next_handle_token();
        let expected_path = expected_request_path(unique_name.as_str(), &token);

        // Subscribe before invoking OpenFile so fast portal responses cannot race ahead of us.
        let mut stream = subscribe_response(&conn, &expected_path)?;

        let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, FILE_CHOOSER_IFACE)
            .map_err(|err| FileChooserError::PortalCallFailed(err.to_string()))?;

        let options = build_options(request, &token);
        let handle_path: OwnedObjectPath = proxy
            .call("OpenFile", &("", request.title.as_str(), options))
            .map_err(|err| FileChooserError::PortalCallFailed(err.to_string()))?;

        if handle_path.as_str() != expected_path {
            stream = subscribe_response(&conn, handle_path.as_str())?;
        }

        if let Some(msg) = stream.next() {
            let msg = msg.map_err(|err| FileChooserError::UnexpectedResponse(err.to_string()))?;
            let (response_code, results): (u32, HashMap<String, OwnedValue>) = msg
                .body()
                .deserialize()
                .map_err(|err| FileChooserError::UnexpectedResponse(err.to_string()))?;
            return parse_response(response_code, &results);
        }

        Err(FileChooserError::UnexpectedResponse(String::from(
            "D-Bus stream closed before portal responded",
        )))
    }
}

fn next_handle_token() -> String {
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("amane_fc_{}_{seq}", std::process::id())
}

fn sanitize_unique_name(unique_name: &str) -> String {
    unique_name
        .trim_start_matches(':')
        .replace('.', "_")
}

fn expected_request_path(unique_name: &str, token: &str) -> String {
    let sender = sanitize_unique_name(unique_name);
    format!("/org/freedesktop/portal/desktop/request/{sender}/{token}")
}

fn subscribe_response(
    conn: &Connection,
    request_path: &str,
) -> Result<MessageIterator, FileChooserError> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_DEST)
        .and_then(|b| b.interface(REQUEST_IFACE))
        .and_then(|b| b.member("Response"))
        .and_then(|b| b.path(request_path))
        .map(|b| b.build())
        .map_err(|err| FileChooserError::PortalCallFailed(err.to_string()))?;

    MessageIterator::for_match_rule(rule, conn, None)
        .map_err(|err| FileChooserError::PortalCallFailed(err.to_string()))
}

fn encode_current_folder(path: &Path) -> Vec<u8> {
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    if bytes.last().copied() != Some(0) {
        bytes.push(0);
    }
    bytes
}

fn build_options(request: &FileChooserRequest, token: &str) -> HashMap<String, Value<'static>> {
    let mut options: HashMap<String, Value<'static>> = HashMap::new();
    options.insert(String::from("handle_token"), Value::from(token.to_string()));
    options.insert(String::from("modal"), Value::from(false));
    options.insert(String::from("multiple"), Value::from(request.multiple));
    options.insert(String::from("directory"), Value::from(request.directory));

    if let Some(label) = request
        .accept_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        options.insert(String::from("accept_label"), Value::from(label.to_string()));
    }

    if let Some(folder) = request.current_folder.as_deref()
        && folder.is_dir()
    {
        options.insert(
            String::from("current_folder"),
            Value::from(encode_current_folder(folder)),
        );
    }

    if !request.directory && !request.filters.is_empty() {
        let encoded_filters: Vec<(String, Vec<(u32, String)>)> = request
            .filters
            .iter()
            .filter(|f| !f.rules.is_empty())
            .map(|f| {
                let rules = f.rules.iter().map(FileFilterRule::to_portal_pair).collect();
                (f.label.clone(), rules)
            })
            .collect();
        if !encoded_filters.is_empty() {
            options.insert(String::from("filters"), Value::from(encoded_filters));
        }
    }

    options
}

fn parse_response(
    response_code: u32,
    results: &HashMap<String, OwnedValue>,
) -> Result<FileChooserOutcome, FileChooserError> {
    match response_code {
        0 => {
            let uris: Vec<String> = results
                .get("uris")
                .and_then(|val| Vec::<String>::try_from(val.try_clone().ok()?).ok())
                .unwrap_or_default();
            let paths: Vec<PathBuf> = uris.iter().filter_map(|u| decode_file_uri(u)).collect();
            if paths.is_empty() {
                Ok(FileChooserOutcome::Cancelled)
            } else {
                Ok(FileChooserOutcome::Selected(paths))
            }
        }
        // 1 = user clicked Cancel; 2 = interaction ended externally (e.g. window closed by WM).
        1 | 2 => Ok(FileChooserOutcome::Cancelled),
        other => Err(FileChooserError::UnexpectedResponse(format!(
            "portal response code {other}"
        ))),
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes a local `file://` URI (with percent-encoding) into a Unix [`PathBuf`].
pub fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let raw_path = if rest.starts_with('/') {
        rest
    } else if rest.starts_with("localhost/") {
        &rest["localhost".len()..]
    } else {
        return None;
    };

    let bytes = raw_path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            decoded.push((hi << 4) | lo);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }

    if decoded.is_empty() {
        return None;
    }

    Some(PathBuf::from(OsString::from_vec(decoded)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_request_path_sanitizes_sender_unique_name() {
        assert_eq!(
            expected_request_path(":1.42", "amane_fc_99_1"),
            "/org/freedesktop/portal/desktop/request/1_42/amane_fc_99_1"
        );
    }

    #[test]
    fn decode_file_uri_handles_spaces_utf8_localhost_and_rejects_remote() {
        assert_eq!(
            decode_file_uri("file:///home/mikko/Pictures/My%20Wallpapers/a%231.png"),
            Some(PathBuf::from("/home/mikko/Pictures/My Wallpapers/a#1.png"))
        );
        assert_eq!(
            decode_file_uri("file://localhost/home/mikko/k%C3%A4ytt%C3%A4j%C3%A4.webp"),
            Some(PathBuf::from("/home/mikko/käyttäjä.webp"))
        );
        assert_eq!(decode_file_uri("https://example.com/a.png"), None);
        assert_eq!(decode_file_uri("file://remote-host/share/a.png"), None);
        assert_eq!(decode_file_uri("file:///broken%2Gescape"), None);
    }

    #[test]
    fn encode_current_folder_appends_single_nul_byte() {
        let encoded = encode_current_folder(Path::new("/home/mikko/Pictures"));
        assert_eq!(encoded, b"/home/mikko/Pictures\0");
    }

    #[test]
    fn build_options_produces_portal_compliant_dbus_signatures() {
        let req = FileChooserRequest::open_file("Choose Lock Screen Photo")
            .accept_label("Select")
            .current_folder("/tmp")
            .filter(FileFilter::new(
                "Images",
                vec![
                    FileFilterRule::Mime(String::from("image/png")),
                    FileFilterRule::Glob(String::from("*.webp")),
                ],
            ));

        let opts = build_options(&req, "tok1");
        assert_eq!(opts["handle_token"].value_signature().to_string(), "s");
        assert_eq!(opts["accept_label"].value_signature().to_string(), "s");
        assert_eq!(opts["modal"].value_signature().to_string(), "b");
        assert_eq!(opts["multiple"].value_signature().to_string(), "b");
        assert_eq!(opts["directory"].value_signature().to_string(), "b");
        assert_eq!(opts["current_folder"].value_signature().to_string(), "ay");
        assert_eq!(opts["filters"].value_signature().to_string(), "a(sa(us))");
    }

    #[test]
    fn parse_response_maps_selected_and_cancelled_codes() {
        let mut results = HashMap::new();
        results.insert(
            String::from("uris"),
            OwnedValue::try_from(Value::from(vec![
                String::from("file:///home/mikko/Walls"),
                String::from("file:///drive_mount/SSD1/My%20Walls"),
            ]))
            .expect("owned value"),
        );

        assert_eq!(
            parse_response(0, &results),
            Ok(FileChooserOutcome::Selected(vec![
                PathBuf::from("/home/mikko/Walls"),
                PathBuf::from("/drive_mount/SSD1/My Walls"),
            ]))
        );
        assert_eq!(parse_response(1, &HashMap::new()), Ok(FileChooserOutcome::Cancelled));
        assert_eq!(parse_response(2, &HashMap::new()), Ok(FileChooserOutcome::Cancelled));
        assert!(matches!(
            parse_response(9, &HashMap::new()),
            Err(FileChooserError::UnexpectedResponse(_))
        ));
    }
}
