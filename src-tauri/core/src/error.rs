use std::fmt;

/// Errors cross to the UI as plain text; cancellation is the only one handled specially.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Msg(String),
    /// The user cancelled a running backup / restore.
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Msg(msg.into()))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Msg(m) => f.write_str(m),
            Error::Cancelled => f.write_str("Cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Msg(s)
    }
}
impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error::Msg(s.to_string())
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Msg(e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Msg(e.to_string())
    }
}
impl From<mysql_async::Error> for Error {
    /// Server errors show only the server's own text, like other clients do.
    fn from(e: mysql_async::Error) -> Self {
        match e {
            mysql_async::Error::Server(s) => Error::Msg(s.message),
            mysql_async::Error::Io(mysql_async::IoError::Io(io)) => Error::Msg(io.to_string()),
            other => Error::Msg(other.to_string()),
        }
    }
}
