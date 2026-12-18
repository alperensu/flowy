//! Sınırlı satır okuma: `read_line` sınırı aşmadan önce belleği doldurabilir; burada satır,
//! sınır aşılınca saklanmadan atılır.

use std::io::{self, BufRead};

#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// Girdi bitti.
    Eof,
    /// Satır (sondaki `\r\n`/`\n` olmadan).
    Text(String),
    /// Satır sınırı aştı; satırın kalanı okunup atıldı.
    TooLong,
}

/// Bir satırı en çok `cap` bayt saklayarak okur.
pub fn read_capped_line<R: BufRead>(r: &mut R, cap: usize) -> io::Result<Line> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let chunk = match r.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            break;
        }
        any = true;
        let (take, found) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > cap + 2 {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        r.consume(take);
        if found {
            break;
        }
    }
    if !any {
        return Ok(Line::Eof);
    }
    if too_long {
        return Ok(Line::TooLong);
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    if buf.len() > cap {
        return Ok(Line::TooLong);
    }
    Ok(Line::Text(String::from_utf8_lossy(&buf).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_lines_and_eof() {
        let mut r = Cursor::new(b"a\r\nbb\n".to_vec());
        assert_eq!(
            read_capped_line(&mut r, 10).unwrap(),
            Line::Text("a".into())
        );
        assert_eq!(
            read_capped_line(&mut r, 10).unwrap(),
            Line::Text("bb".into())
        );
        assert_eq!(read_capped_line(&mut r, 10).unwrap(), Line::Eof);
    }

    #[test]
    fn last_line_without_newline_is_returned() {
        let mut r = Cursor::new(b"abc".to_vec());
        assert_eq!(
            read_capped_line(&mut r, 10).unwrap(),
            Line::Text("abc".into())
        );
    }

    #[test]
    fn oversize_line_is_dropped_and_the_next_one_still_reads() {
        let mut data = vec![b'x'; 5000];
        data.push(b'\n');
        data.extend_from_slice(b"ok\n");
        let mut r = Cursor::new(data);
        assert_eq!(read_capped_line(&mut r, 1000).unwrap(), Line::TooLong);
        assert_eq!(
            read_capped_line(&mut r, 1000).unwrap(),
            Line::Text("ok".into())
        );
    }

    #[test]
    fn line_exactly_at_the_cap_is_accepted() {
        let mut data = vec![b'x'; 100];
        data.push(b'\n');
        let mut r = Cursor::new(data.clone());
        assert!(matches!(read_capped_line(&mut r, 100).unwrap(), Line::Text(t) if t.len() == 100));
        let mut r = Cursor::new(data);
        assert_eq!(read_capped_line(&mut r, 99).unwrap(), Line::TooLong);
    }
}
