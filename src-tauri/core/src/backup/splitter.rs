//! Streaming SQL script splitter. Feed chunks with [`SqlSplitter::push`], get back the complete
//! statements found so far (without the trailing delimiter).
//!
//! Understands quotes, comments, MySQL backslash escapes and `DELIMITER` directives (mysqldump and
//! our own trigger / routine dumps), PostgreSQL dollar-quoting and E'' strings, and skips psql
//! meta-commands (`\connect` …). Works on bytes: MySQL dumps may hold raw binary data, and every
//! character that matters here is ASCII.

use crate::types::DbType;
use memchr::{memchr, memchr2, memmem};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    /// Inside quotes; the byte is the closing quote.
    Quoted(u8),
    Line,
    Block,
    Dollar,
}

pub struct SqlSplitter {
    dialect: DbType,
    buf: Vec<u8>,
    pos: usize,
    start: usize,
    mode: Mode,
    tag: Vec<u8>,
    /// Backslash escapes apply inside the current quotes.
    escapes: bool,
    delimiter: Vec<u8>,
    /// The current statement has something besides whitespace and comments.
    content: bool,
    /// Lines skipped because they were client directives, not SQL.
    pub skipped_directives: u64,
}

/// Longest dollar-quote tag plus its two `$`.
const MAX_TAG: usize = 66;

fn ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

fn dollar_tag(b: &[u8]) -> Option<&[u8]> {
    let len = b[1..].iter().position(|c| *c == b'$')?;
    let name = &b[1..=len];
    let valid = name.first().is_none_or(|c| c.is_ascii_alphabetic() || *c == b'_' || *c >= 0x80)
        && name.iter().all(|c| ident_char(*c));
    valid.then(|| &b[..len + 2])
}

/// `DELIMITER xx` → `xx`
fn delimiter_directive(line: &[u8]) -> Option<Vec<u8>> {
    let word = line.get(..9)?;
    if !word.eq_ignore_ascii_case(b"DELIMITER") || !line.get(9)?.is_ascii_whitespace() {
        return None;
    }
    let mut rest = line[9..].split(u8::is_ascii_whitespace).filter(|w| !w.is_empty());
    let found = rest.next()?.to_vec();
    rest.next().is_none().then_some(found)
}

impl SqlSplitter {
    pub fn new(dialect: DbType) -> Self {
        SqlSplitter {
            dialect,
            buf: vec![],
            pos: 0,
            start: 0,
            mode: Mode::Normal,
            tag: vec![],
            escapes: false,
            delimiter: b";".to_vec(),
            content: false,
            skipped_directives: 0,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        self.scan(false)
    }

    pub fn end(&mut self) -> Vec<Vec<u8>> {
        let mut out = self.scan(true);
        self.emit(&mut out, self.buf.len(), self.buf.len());
        self.buf.clear();
        self.pos = 0;
        self.start = 0;
        out
    }

    fn emit(&mut self, out: &mut Vec<Vec<u8>>, end: usize, next: usize) {
        let stmt = self.buf[self.start..end].trim_ascii();
        if self.content && !stmt.is_empty() {
            out.push(stmt.to_vec());
        }
        self.pos = next;
        self.start = next;
        self.content = false;
    }

    fn scan(&mut self, last: bool) -> Vec<Vec<u8>> {
        let mut out = vec![];
        while self.pos < self.buf.len() {
            let more = match self.mode {
                Mode::Normal => self.normal(last, &mut out),
                Mode::Quoted(q) => self.quoted(q, last),
                Mode::Line => self.until(b"\n"),
                Mode::Block => self.until(b"*/"),
                Mode::Dollar => {
                    let tag = std::mem::take(&mut self.tag);
                    let found = self.until(&tag);
                    self.tag = tag;
                    found
                }
            };
            if !more {
                break;
            }
        }
        // Drop what has been consumed so the buffer only holds the pending statement.
        if self.start > 0 {
            self.buf.drain(..self.start);
            self.pos -= self.start;
            self.start = 0;
        }
        out
    }

    /// Skips past `end` and returns to normal mode, or waits for more input.
    fn until(&mut self, end: &[u8]) -> bool {
        match memmem::find(&self.buf[self.pos..], end) {
            Some(i) => {
                self.pos += i + end.len();
                self.mode = Mode::Normal;
                true
            }
            None => {
                self.pos = self.pos.max((self.buf.len() + 1).saturating_sub(end.len()));
                false
            }
        }
    }

    fn quoted(&mut self, q: u8, last: bool) -> bool {
        let len = self.buf.len();
        let rest = &self.buf[self.pos..];
        let found = if self.escapes && q != b'`' { memchr2(q, b'\\', rest) } else { memchr(q, rest) };
        let Some(i) = found else {
            self.pos = len;
            return false;
        };
        let at = self.pos + i;
        // An escape or a doubled quote needs the next byte.
        if at + 1 >= len && !last {
            self.pos = at;
            return false;
        }
        let next = self.buf.get(at + 1).copied();
        if self.buf[at] == b'\\' || next == Some(q) {
            self.pos = (at + 2).min(len);
        } else {
            self.mode = Mode::Normal;
            self.pos = at + 1;
        }
        true
    }

    fn enter(&mut self, mode: Mode, skip: usize) -> bool {
        self.mode = mode;
        self.pos += skip;
        true
    }

    /// Handles one byte outside quotes and comments. False when more input is needed to decide.
    fn normal(&mut self, last: bool, out: &mut Vec<Vec<u8>>) -> bool {
        let mysql = self.dialect == DbType::Mysql;
        let pos = self.pos;
        let len = self.buf.len();
        let ch = self.buf[pos];
        let have = |n: usize| last || pos + n <= len;
        let at = |i: usize| self.buf.get(i).copied();
        let before = |n: usize| pos.checked_sub(n).and_then(at);

        let line_start = before(1).is_none_or(|b| b == b'\n');
        if !self.content && line_start && matches!(ch, b'D' | b'd' | b'\\') {
            let eol = match memchr(b'\n', &self.buf[pos..]) {
                Some(i) => pos + i,
                None if last => len,
                None => return false,
            };
            let directive = if mysql { delimiter_directive(&self.buf[pos..eol]) } else { None };
            if directive.is_some() || (!mysql && ch == b'\\') {
                if let Some(d) = directive {
                    self.delimiter = d;
                }
                self.skipped_directives += 1;
                self.pos = (eol + 1).min(len);
                self.start = self.pos;
                return true;
            }
        }
        if ch == self.delimiter[0] {
            if !have(self.delimiter.len()) {
                return false;
            }
            if self.buf[pos..].starts_with(&self.delimiter) {
                self.emit(out, pos, pos + self.delimiter.len());
                return true;
            }
        }
        match ch {
            b'-' | b'/' if !have(3) => return false,
            b'$' if !mysql && !have(MAX_TAG) => return false,
            // MySQL needs whitespace after "--"; PostgreSQL does not.
            b'-' if at(pos + 1) == Some(b'-')
                && (!mysql || at(pos + 2).is_none_or(|b| b.is_ascii_whitespace())) =>
            {
                return self.enter(Mode::Line, 2)
            }
            b'#' if mysql => return self.enter(Mode::Line, 1),
            b'/' if at(pos + 1) == Some(b'*') => {
                // /*! … */ and /*+ … */ are executed by MySQL, so they count as content.
                if matches!(at(pos + 2), Some(b'!' | b'+')) {
                    self.content = true;
                }
                return self.enter(Mode::Block, 2);
            }
            b'\'' => {
                let e_string = matches!(before(1), Some(b'E' | b'e')) && !before(2).is_some_and(ident_char);
                self.escapes = mysql || e_string;
                self.content = true;
                return self.enter(Mode::Quoted(ch), 1);
            }
            b'"' => {
                self.escapes = mysql;
                self.content = true;
                return self.enter(Mode::Quoted(ch), 1);
            }
            b'`' if mysql => {
                self.content = true;
                return self.enter(Mode::Quoted(ch), 1);
            }
            b'$' if !mysql && !before(1).is_some_and(ident_char) => {
                let window = &self.buf[pos..len.min(pos + MAX_TAG)];
                if let Some(tag) = dollar_tag(window) {
                    self.tag = tag.to_vec();
                    self.content = true;
                    return self.enter(Mode::Dollar, self.tag.len());
                }
            }
            _ => {}
        }
        if !ch.is_ascii_whitespace() {
            self.content = true;
        }
        self.pos += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Splits in one go and in every small chunk size; all must agree.
    fn split(dialect: DbType, sql: &[u8]) -> Vec<String> {
        let run = |size: usize| {
            let mut s = SqlSplitter::new(dialect);
            let mut out = vec![];
            for c in sql.chunks(size) {
                out.extend(s.push(c));
            }
            out.extend(s.end());
            out
        };
        let whole = run(sql.len().max(1));
        for size in [1, 2, 3, 7, 64] {
            assert_eq!(run(size), whole, "chunk size {size}");
        }
        whole.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect()
    }

    #[test]
    fn mysql() {
        let my = |s: &str| split(DbType::Mysql, s.as_bytes());
        assert_eq!(my("SELECT ';'; -- a;b\nSELECT \"x\\\";y\";"), ["SELECT ';'", "-- a;b\nSELECT \"x\\\";y\""]);
        assert_eq!(my("SELECT 'it''s;' , `a;``b`;;  ; # c;\nSELECT 2"), ["SELECT 'it''s;' , `a;``b`", "# c;\nSELECT 2"]);
        assert_eq!(my("SELECT 5--1; SELECT 2"), ["SELECT 5--1", "SELECT 2"]);
        assert_eq!(my("/*!40101 SET NAMES utf8 */;\n/* only; comment */;\n-- end\n"), ["/*!40101 SET NAMES utf8 */"]);
        assert_eq!(
            my("DELIMITER ;;\nCREATE TRIGGER t BEGIN SET @a=1; END;;\nDELIMITER ;\nSELECT 1;"),
            ["CREATE TRIGGER t BEGIN SET @a=1; END", "SELECT 1"]
        );
        assert_eq!(my("SELECT 'a\\\\'; SELECT 'b'"), ["SELECT 'a\\\\'", "SELECT 'b'"]);
    }

    #[test]
    fn postgres() {
        let pg = |s: &str| split(DbType::Postgres, s.as_bytes());
        assert_eq!(pg("SELECT 'a\\'; SELECT E'a\\';b'; SELECT 1--x;\n;"), [
            "SELECT 'a\\'",
            "SELECT E'a\\';b'",
            "SELECT 1--x;"
        ]);
        assert_eq!(pg("CREATE FUNCTION f() AS $fn$ a; $$ b; $fn$ LANGUAGE sql; SELECT $1;"), [
            "CREATE FUNCTION f() AS $fn$ a; $$ b; $fn$ LANGUAGE sql",
            "SELECT $1"
        ]);
        assert_eq!(pg("\\connect db\nSELECT 1;\n\\unrestrict x\n"), ["SELECT 1"]);
        assert_eq!(pg("SELECT \"a;b\", 'ไทย;' ;"), ["SELECT \"a;b\", 'ไทย;'"]);
    }

    #[test]
    fn raw_bytes_survive() {
        let mut s = SqlSplitter::new(DbType::Mysql);
        let out = s.push(b"INSERT INTO t VALUES (_binary '\xff\x00\\'\xfe;');");
        assert_eq!(out, [b"INSERT INTO t VALUES (_binary '\xff\x00\\'\xfe;')".to_vec()]);
    }
}
