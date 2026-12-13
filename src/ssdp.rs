//! Minimal SSDP (HTTPU) message parsing.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    MSearch,
    Notify,
    /// `HTTP/1.x 200` search response.
    Response,
}

#[derive(Debug)]
pub struct Message<'a> {
    pub kind: Kind,
    headers: Vec<(&'a str, &'a str)>,
}

impl<'a> Message<'a> {
    /// Case-insensitive header lookup; value is trimmed.
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
    }

    pub fn st(&self) -> Option<&'a str> {
        self.header("ST").filter(|s| !s.is_empty())
    }

    pub fn nt(&self) -> Option<&'a str> {
        self.header("NT").filter(|s| !s.is_empty())
    }

    /// MX in seconds, if present and a valid non-negative integer.
    pub fn mx(&self) -> Option<u64> {
        self.header("MX").and_then(|v| v.parse::<u64>().ok())
    }
}

/// Parse an SSDP datagram. Returns `None` for anything that is not an
/// M-SEARCH, NOTIFY, or 200 response with a well-formed header block.
pub fn parse(buf: &[u8]) -> Option<Message<'_>> {
    // Only the header block matters; tolerate a missing final blank line.
    let end = find_header_end(buf).unwrap_or(buf.len());
    let text = std::str::from_utf8(&buf[..end]).ok()?;
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));

    let start = lines.next()?.trim();
    let mut parts = start.split_ascii_whitespace();
    let first = parts.next()?;
    let kind = if first.eq_ignore_ascii_case("M-SEARCH") {
        Kind::MSearch
    } else if first.eq_ignore_ascii_case("NOTIFY") {
        Kind::Notify
    } else if first.len() >= 5 && first[..5].eq_ignore_ascii_case("HTTP/") {
        if parts.next()? != "200" {
            return None;
        }
        Kind::Response
    } else {
        return None;
    };
    if kind != Kind::Response {
        // "<METHOD> * HTTP/1.1"
        parts.next()?;
        let ver = parts.next()?;
        if !(ver.len() >= 5 && ver[..5].eq_ignore_ascii_case("HTTP/")) {
            return None;
        }
    }

    let mut headers = Vec::with_capacity(12);
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':')?;
        let k = k.trim();
        if k.is_empty() {
            return None;
        }
        headers.push((k, v.trim()));
    }
    Some(Message { kind, headers })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// Case-insensitive allow-list of ST/NT values. Entries must already be lowercase.
#[derive(Debug, Clone)]
pub struct StFilter {
    allow: Vec<String>,
}

impl StFilter {
    pub fn new(allow: &[String]) -> Self {
        Self {
            allow: allow
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .collect(),
        }
    }

    pub fn allows(&self, value: &str) -> bool {
        let v = value.trim();
        self.allow.iter().any(|a| a.eq_ignore_ascii_case(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSEARCH: &[u8] = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nST: roku:ecp\r\nMX: 3\r\n\r\n";

    #[test]
    fn parses_msearch() {
        let m = parse(MSEARCH).unwrap();
        assert_eq!(m.kind, Kind::MSearch);
        assert_eq!(m.st(), Some("roku:ecp"));
        assert_eq!(m.mx(), Some(3));
        assert_eq!(m.header("man"), Some("\"ssdp:discover\""));
    }

    #[test]
    fn parses_mixed_case_and_padding() {
        let raw = b"m-search * http/1.1\r\nhost:239.255.255.250:1900\r\nsT:    urn:dial-multiscreen-org:service:dial:1   \r\nmx:1\r\n\r\n";
        let m = parse(raw).unwrap();
        assert_eq!(m.kind, Kind::MSearch);
        assert_eq!(m.st(), Some("urn:dial-multiscreen-org:service:dial:1"));
        assert_eq!(m.mx(), Some(1));
    }

    #[test]
    fn parses_bare_lf_and_missing_terminator() {
        let m = parse(b"M-SEARCH * HTTP/1.1\nST: ssdp:all\nMX: 2").unwrap();
        assert_eq!(m.st(), Some("ssdp:all"));
        assert_eq!(m.mx(), Some(2));
    }

    #[test]
    fn mx_missing_or_garbage() {
        let m = parse(b"M-SEARCH * HTTP/1.1\r\nST: roku:ecp\r\n\r\n").unwrap();
        assert_eq!(m.mx(), None);
        let m = parse(b"M-SEARCH * HTTP/1.1\r\nST: roku:ecp\r\nMX: soon\r\n\r\n").unwrap();
        assert_eq!(m.mx(), None);
        let m = parse(b"M-SEARCH * HTTP/1.1\r\nST: roku:ecp\r\nMX: -1\r\n\r\n").unwrap();
        assert_eq!(m.mx(), None);
    }

    #[test]
    fn parses_notify_and_response() {
        let n = parse(b"NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nNT: roku:ecp\r\nNTS: ssdp:alive\r\nLOCATION: http://192.168.5.20:8060/\r\n\r\n").unwrap();
        assert_eq!(n.kind, Kind::Notify);
        assert_eq!(n.nt(), Some("roku:ecp"));
        assert_eq!(n.header("nts"), Some("ssdp:alive"));
        // LOCATION contains colons; only the first splits.
        assert_eq!(n.header("location"), Some("http://192.168.5.20:8060/"));

        let r = parse(b"HTTP/1.1 200 OK\r\nCache-Control: max-age=3600\r\nST: roku:ecp\r\nLOCATION: http://192.168.5.20:8060/\r\n\r\n").unwrap();
        assert_eq!(r.kind, Kind::Response);
        assert_eq!(r.st(), Some("roku:ecp"));
    }

    #[test]
    fn rejects_other_messages() {
        assert!(parse(b"HTTP/1.1 404 Not Found\r\n\r\n").is_none());
        assert!(parse(b"GET / HTTP/1.1\r\n\r\n").is_none());
        assert!(parse(b"M-SEARCH\r\n\r\n").is_none());
        assert!(parse(b"M-SEARCH * HTTP/1.1\r\nno colon here\r\n\r\n").is_none());
        assert!(parse(b"\xff\xfe garbage").is_none());
        assert!(parse(b"").is_none());
    }

    #[test]
    fn empty_st_is_none() {
        let m = parse(b"M-SEARCH * HTTP/1.1\r\nST:\r\n\r\n").unwrap();
        assert_eq!(m.st(), None);
    }

    #[test]
    fn filter_matches_case_insensitively() {
        let f = StFilter::new(&["roku:ecp".into(), "ssdp:all".into()]);
        assert!(f.allows("roku:ecp"));
        assert!(f.allows("  ROKU:ECP "));
        assert!(f.allows("ssdp:all"));
        assert!(!f.allows("urn:schemas-upnp-org:device:MediaRenderer:1"));
        assert!(!f.allows("roku:ecp:extra"));
        assert!(!f.allows(""));
    }
}
