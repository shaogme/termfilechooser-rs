use std::{
    ffi::OsString,
    fmt::{self, Debug, Formatter},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error as SerdeError, Visitor},
};
use url::Url;

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct LocalPath(PathBuf);

impl LocalPath {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(PathBuf::from(OsString::from_vec(bytes)))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_os_str().as_bytes()
    }

    pub fn contains_nul(&self) -> bool {
        self.as_bytes().contains(&0)
    }

    pub fn file_uri(&self) -> Option<String> {
        Url::from_file_path(&self.0).ok().map(|url| url.to_string())
    }
}

impl Debug for LocalPath {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("LocalPath([redacted])")
    }
}

impl Serialize for LocalPath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_bytes(self.as_bytes())
    }
}

impl<'de> Deserialize<'de> for LocalPath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PathByteVisitor;

        impl<'de> Visitor<'de> for PathByteVisitor {
            type Value = LocalPath;

            fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
                formatter.write_str("a CBOR byte string containing a Unix path")
            }

            fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E>
            where
                E: SerdeError,
            {
                Ok(LocalPath::from_bytes(value.to_vec()))
            }

            fn visit_byte_buf<E>(self, value: Vec<u8>) -> Result<Self::Value, E>
            where
                E: SerdeError,
            {
                Ok(LocalPath::from_bytes(value))
            }
        }

        deserializer.deserialize_byte_buf(PathByteVisitor)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::LocalPath;

    #[test]
    fn local_path_preserves_non_utf8_bytes() {
        let original = LocalPath::from_bytes(vec![b'/', b't', b'm', b'p', b'/', 0xff]);
        let round_trip = LocalPath::from_bytes(original.as_bytes().to_vec());
        assert_eq!(round_trip, original);
        assert!(round_trip.as_path().to_str().is_none());
    }

    #[test]
    fn local_path_reports_nul_without_lossy_conversion() {
        let path = LocalPath::from_bytes(vec![b'/', b'a', 0, b'b']);
        assert!(path.contains_nul());
    }

    #[test]
    fn file_uri_uses_percent_encoding_for_uri_delimiters() {
        let path = LocalPath::new(PathBuf::from("/tmp/a b#c%$.txt"));
        let uri = path
            .file_uri()
            .expect("absolute path should form a file URI");
        assert!(uri.contains("a%20b%23c%25$.txt"));
        assert!(!uri.contains("#c"));
    }

    #[test]
    fn file_uri_percent_encodes_non_utf8_path_bytes_without_replacement() {
        let path = LocalPath::from_bytes(vec![b'/', b't', b'm', b'p', b'/', 0xff]);
        let uri = path
            .file_uri()
            .expect("URL builder should encode raw Unix path bytes");
        assert!(uri.ends_with("%FF"));
        assert!(!uri.contains('\u{fffd}'));
    }
}
