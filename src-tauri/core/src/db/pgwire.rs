//! A small PostgreSQL client that keeps every value in the server's own text form.
//!
//! The usual Rust drivers decode binary values and need to know every type; a database client has
//! to show whatever comes back, exactly. This speaks the protocol directly (messages from the
//! `postgres-protocol` crate): the simple query protocol for user SQL, and the extended one for
//! statements with parameters.

use super::{with_timeout, PooledConn};
use crate::error::{err, Error, Result};
use bytes::{BufMut, BytesMut};
use fallible_iterator::FallibleIterator;
use postgres_protocol::authentication::{md5_hash, sasl};
use postgres_protocol::message::{backend::Message, frontend};
use postgres_protocol::IsNull;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

pub type Oid = u32;
pub type Row = Vec<Option<String>>;

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub table_oid: Oid,
    pub column_id: i16,
    pub type_oid: Oid,
}

/// The outcome of one statement.
#[derive(Debug, Default)]
pub struct PgResult {
    pub fields: Vec<Field>,
    pub rows: Vec<Row>,
    /// Command tag, e.g. `SELECT 5`, `INSERT 0 1`, `CREATE TABLE`.
    pub tag: String,
}

impl PgResult {
    /// The tag without its counters.
    pub fn command(&self) -> String {
        let words: Vec<&str> = self.tag.split(' ').take_while(|w| w.parse::<u64>().is_err()).collect();
        words.join(" ")
    }

    pub fn affected(&self) -> u64 {
        self.tag.rsplit(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0)
    }
}

pub struct PgOptions<'a> {
    pub host: &'a str,
    pub port: u16,
    pub user: &'a str,
    pub password: Option<&'a str>,
    pub database: Option<&'a str>,
    pub ssl: bool,
}

trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> Stream for T {}

pub struct PgConn {
    stream: Box<dyn Stream>,
    buf: BytesMut,
    /// Transaction status from the last ReadyForQuery: `I`dle, in `T`ransaction or `E`rror.
    status: u8,
    broken: bool,
}

fn io_err(e: impl std::fmt::Display) -> Error {
    Error::Msg(e.to_string())
}

/// `'text'`, escaped so it is safe whatever `standard_conforming_strings` is.
pub fn lit(s: &str) -> String {
    let quoted = s.replace('\'', "''");
    if quoted.contains('\\') {
        format!("E'{}'", quoted.replace('\\', "\\\\"))
    } else {
        format!("'{quoted}'")
    }
}

pub fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

impl PgConn {
    pub async fn connect(o: &PgOptions<'_>) -> Result<PgConn> {
        with_timeout(o.host, o.port, Self::open(o)).await
    }

    async fn open(o: &PgOptions<'_>) -> Result<PgConn> {
        let tcp = TcpStream::connect((o.host, o.port))
            .await
            .map_err(|e| format!("Could not connect to {}:{} — {e}", o.host, o.port))?;
        let _ = tcp.set_nodelay(true);
        let stream: Box<dyn Stream> = if o.ssl { start_tls(tcp, o.host).await? } else { Box::new(tcp) };
        let mut c = PgConn { stream, buf: BytesMut::with_capacity(64 * 1024), status: b'I', broken: false };

        let mut out = BytesMut::new();
        // Without a database name the server uses the user name.
        let params = [
            ("user", o.user),
            ("database", o.database.unwrap_or(o.user)),
            ("client_encoding", "UTF8"),
            ("application_name", "ConnectD"),
        ];
        frontend::startup_message(params, &mut out).map_err(io_err)?;
        c.send(&out).await?;
        c.authenticate(o).await?;
        Ok(c)
    }

    async fn authenticate(&mut self, o: &PgOptions<'_>) -> Result<()> {
        let password = || -> Result<&[u8]> {
            o.password
                .map(str::as_bytes)
                .ok_or_else(|| "The server asks for a password, but none was given".into())
        };
        let mut scram: Option<sasl::ScramSha256> = None;
        loop {
            let mut out = BytesMut::new();
            match self.read().await? {
                Message::AuthenticationOk
                | Message::ParameterStatus(_)
                | Message::BackendKeyData(_)
                | Message::NoticeResponse(_) => {}
                Message::AuthenticationCleartextPassword => {
                    frontend::password_message(password()?, &mut out).map_err(io_err)?
                }
                Message::AuthenticationMd5Password(m) => {
                    let hash = md5_hash(o.user.as_bytes(), password()?, m.salt());
                    frontend::password_message(hash.as_bytes(), &mut out).map_err(io_err)?
                }
                Message::AuthenticationSasl(m) => {
                    let offered: Vec<String> =
                        m.mechanisms().map(|s| Ok(s.to_string())).collect().map_err(io_err)?;
                    if !offered.iter().any(|s| s == sasl::SCRAM_SHA_256) {
                        return err("The server requires a login method ConnectD does not support");
                    }
                    let s = sasl::ScramSha256::new(password()?, sasl::ChannelBinding::unsupported());
                    frontend::sasl_initial_response(sasl::SCRAM_SHA_256, s.message(), &mut out)
                        .map_err(io_err)?;
                    scram = Some(s);
                }
                Message::AuthenticationSaslContinue(m) => {
                    let s = scram.as_mut().ok_or("Unexpected login message from the server")?;
                    s.update(m.data()).map_err(io_err)?;
                    frontend::sasl_response(s.message(), &mut out).map_err(io_err)?;
                }
                Message::AuthenticationSaslFinal(m) => {
                    let s = scram.as_mut().ok_or("Unexpected login message from the server")?;
                    s.finish(m.data()).map_err(io_err)?;
                }
                Message::ErrorResponse(e) => return Err(server_error(e.fields())),
                Message::ReadyForQuery(r) => {
                    self.status = r.status();
                    return Ok(());
                }
                _ => return err("The server requires a login method ConnectD does not support"),
            }
            if !out.is_empty() {
                self.send(&out).await?;
            }
        }
    }

    async fn send(&mut self, data: &[u8]) -> Result<()> {
        let r = async {
            self.stream.write_all(data).await?;
            self.stream.flush().await
        }
        .await;
        r.map_err(|e| {
            self.broken = true;
            io_err(e)
        })
    }

    async fn read(&mut self) -> Result<Message> {
        loop {
            match Message::parse(&mut self.buf) {
                Ok(Some(m)) => return Ok(m),
                Ok(None) => {}
                Err(e) => {
                    self.broken = true;
                    return Err(io_err(e));
                }
            }
            self.buf.reserve(64 * 1024);
            match self.stream.read_buf(&mut self.buf).await {
                Ok(0) => {
                    self.broken = true;
                    return err("Connection terminated unexpectedly");
                }
                Ok(_) => {}
                Err(e) => {
                    self.broken = true;
                    return Err(io_err(e));
                }
            }
        }
    }

    /// Runs one or more `;`-separated statements; one result each. The first error wins.
    pub async fn simple(&mut self, sql: &[u8]) -> Result<Vec<PgResult>> {
        if sql.contains(&0) {
            return err("SQL can't contain a NUL character");
        }
        let mut out = BytesMut::with_capacity(sql.len() + 6);
        out.put_u8(b'Q');
        out.put_i32(sql.len() as i32 + 5);
        out.put_slice(sql);
        out.put_u8(0);
        self.exchange(&out).await
    }

    /// Runs `sql` and returns the rows of its last statement.
    pub async fn rows(&mut self, sql: &str) -> Result<Vec<Row>> {
        Ok(self.simple(sql.as_bytes()).await?.pop().map(|r| r.rows).unwrap_or_default())
    }

    pub async fn exec(&mut self, sql: &str) -> Result<()> {
        self.simple(sql.as_bytes()).await.map(|_| ())
    }

    /// Runs one statement with text parameters; the server infers their types.
    pub async fn params(&mut self, sql: &str, values: &[Option<String>]) -> Result<PgResult> {
        let mut out = BytesMut::new();
        frontend::parse("", sql, [], &mut out).map_err(io_err)?;
        frontend::bind(
            "",
            "",
            [0i16],
            values,
            |v, buf| match v {
                Some(s) => {
                    buf.put_slice(s.as_bytes());
                    Ok(IsNull::No)
                }
                None => Ok(IsNull::Yes),
            },
            [0i16],
            &mut out,
        )
        .map_err(|_| "Could not send the values to the server")?;
        frontend::describe(b'P', "", &mut out).map_err(io_err)?;
        frontend::execute("", 0, &mut out).map_err(io_err)?;
        frontend::sync(&mut out);
        Ok(self.exchange(&out).await?.pop().unwrap_or_default())
    }

    /// Sends a request and reads everything up to ReadyForQuery.
    async fn exchange(&mut self, request: &[u8]) -> Result<Vec<PgResult>> {
        self.send(request).await?;
        let mut results = vec![];
        let mut current = PgResult::default();
        let mut failure = None;
        loop {
            match self.read().await? {
                Message::RowDescription(b) => {
                    let fields = b.fields().map(|f| {
                        Ok(Field {
                            name: f.name().to_string(),
                            table_oid: f.table_oid(),
                            column_id: f.column_id(),
                            type_oid: f.type_oid(),
                        })
                    });
                    current.fields = fields.collect().unwrap_or_default();
                }
                Message::DataRow(b) => {
                    let data = b.buffer();
                    let row = b.ranges().map(|r| {
                        Ok(r.map(|r| String::from_utf8_lossy(&data[r]).into_owned()))
                    });
                    current.rows.push(row.collect().map_err(io_err)?);
                }
                Message::CommandComplete(b) => {
                    current.tag = b.tag().unwrap_or_default().to_string();
                    results.push(std::mem::take(&mut current));
                }
                Message::EmptyQueryResponse => results.push(std::mem::take(&mut current)),
                Message::ErrorResponse(b) => {
                    failure.get_or_insert(server_error(b.fields()));
                }
                Message::CopyInResponse(_) => {
                    let mut out = BytesMut::new();
                    frontend::copy_fail("COPY FROM STDIN is not supported by ConnectD", &mut out)
                        .map_err(io_err)?;
                    self.send(&out).await?;
                }
                Message::ReadyForQuery(b) => {
                    self.status = b.status();
                    return match failure {
                        Some(e) => Err(e),
                        None => Ok(results),
                    };
                }
                _ => {} // notices, parameter changes, COPY OUT data
            }
        }
    }

    /// Says goodbye; dropping the connection without this is fine too.
    pub async fn close(mut self) {
        let mut out = BytesMut::new();
        frontend::terminate(&mut out);
        let _ = self.send(&out).await;
        let _ = self.stream.shutdown().await;
    }
}

impl PooledConn for PgConn {
    fn healthy(&self) -> bool {
        !self.broken
    }
    fn in_transaction(&self) -> bool {
        self.status != b'I'
    }
    async fn check_alive(&mut self) -> bool {
        let ping = tokio::time::timeout(std::time::Duration::from_secs(5), self.simple(b"")).await;
        matches!(ping, Ok(Ok(_)))
    }
}

/// Encrypted, but the certificate isn't checked (many servers use self-signed ones).
async fn start_tls(mut tcp: TcpStream, host: &str) -> Result<Box<dyn Stream>> {
    let mut out = BytesMut::new();
    frontend::ssl_request(&mut out);
    tcp.write_all(&out).await?;
    if tcp.read_u8().await? != b'S' {
        return err("The server does not support SSL connections");
    }
    let tls = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(io_err)?;
    let stream = tokio_native_tls::TlsConnector::from(tls).connect(host, tcp).await.map_err(io_err)?;
    Ok(Box::new(stream))
}

fn server_error(mut fields: postgres_protocol::message::backend::ErrorFields<'_>) -> Error {
    let mut message = String::from("The server reported an error");
    while let Ok(Some(f)) = fields.next() {
        if f.type_() == b'M' {
            message = String::from_utf8_lossy(f.value_bytes()).into_owned();
        }
    }
    Error::Msg(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        let r = |t: &str| PgResult { tag: t.into(), ..Default::default() };
        assert_eq!((r("SELECT 5").command().as_str(), r("SELECT 5").affected()), ("SELECT", 5));
        assert_eq!((r("INSERT 0 3").command().as_str(), r("INSERT 0 3").affected()), ("INSERT", 3));
        assert_eq!((r("CREATE TABLE").command().as_str(), r("CREATE TABLE").affected()), ("CREATE TABLE", 0));
    }

    #[test]
    fn literals_are_escaped() {
        assert_eq!(lit("a'b"), "'a''b'");
        assert_eq!(lit("a\\'b"), "E'a\\\\''b'");
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
    }
}
