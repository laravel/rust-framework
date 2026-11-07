//! Reading a payload from the application: `<length>:<version>:<token hash>:<value>`, where
//! the length counts the bytes after its colon.

/// A payload, as its bytes arrive.
#[derive(Debug, Default)]
pub(super) struct Frame {
    buffer: Vec<u8>,
    header: Option<Header>,
    /// The header's colons found so far, and how far the buffer has been searched for them.
    colons: Vec<usize>,
    scanned: usize,
}

/// The most bytes a header may have: its length, version and token hash are short.
const MAX_HEADER: usize = 256;

/// A header that's still missing a colon after [`MAX_HEADER`] bytes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct HeaderTooLong;

#[derive(Debug)]
struct Header {
    length: usize,
    version: String,
    token_hash: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Payload {
    pub(super) version: String,
    pub(super) token_hash: String,
    pub(super) value: Vec<u8>,
}

impl Frame {
    /// Add the bytes that arrived. A header that hasn't ended within [`MAX_HEADER`] bytes is an error.
    pub(super) fn append(&mut self, bytes: &[u8]) -> Result<(), HeaderTooLong> {
        self.buffer.extend_from_slice(bytes);
        if self.header.is_some() {
            return Ok(());
        }

        // Search only the bytes that are new, so a header that arrives a byte at a time stays linear...
        let end = self.buffer.len().min(MAX_HEADER);
        for index in self.scanned..end {
            if self.buffer[index] == b':' {
                self.colons.push(index);
                if self.colons.len() == 3 {
                    break;
                }
            }
        }
        self.scanned = end;

        let [first, second, third] = self.colons[..] else {
            return if self.buffer.len() > MAX_HEADER {
                Err(HeaderTooLong)
            } else {
                Ok(())
            };
        };
        let text = |range: std::ops::Range<usize>| String::from_utf8_lossy(&self.buffer[range]).into_owned();
        // A length that isn't a number is `0`, as Nightwatch's agent reads it...
        let length = text(0..first).trim().parse().unwrap_or(0);
        self.header = Some(Header {
            length,
            version: text(first + 1..second),
            token_hash: text(second + 1..third),
        });
        self.buffer.drain(..=third);

        Ok(())
    }

    pub(super) fn received(&self) -> usize {
        self.header
            .as_ref()
            .map_or(0, |header| header.version.len() + header.token_hash.len() + 2)
            + self.buffer.len()
    }

    /// The token hash the payload says it has, once its header has arrived.
    pub(super) fn token_hash(&self) -> Option<&str> {
        self.header.as_ref().map(|header| header.token_hash.as_str())
    }

    /// The length the payload says it has, once its header has arrived.
    pub(super) fn length(&self) -> Option<usize> {
        self.header.as_ref().map(|header| header.length)
    }

    /// Whether every byte has arrived: exactly the length, as the agent checks.
    pub(super) fn is_complete(&self) -> bool {
        self.length() == Some(self.received())
    }

    /// The payload, once it's complete.
    pub(super) fn into_payload(self) -> Option<Payload> {
        if !self.is_complete() {
            return None;
        }
        let header = self.header?;
        Some(Payload {
            version: header.version,
            token_hash: header.token_hash,
            value: self.buffer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_are_read_as_they_arrive() {
        let mut frame = Frame::default();
        for chunk in [&b"17:v1"[..], b":abcdefg:abc", b"123"] {
            assert!(!frame.is_complete());
            frame.append(chunk).unwrap();
        }

        assert_eq!(
            frame.into_payload(),
            Some(Payload {
                version: "v1".to_owned(),
                token_hash: "abcdefg".to_owned(),
                value: b"abc123".to_vec(),
            })
        );
    }

    #[test]
    fn values_may_have_colons_of_their_own() {
        let mut frame = Frame::default();
        frame.append(br#"20:v1:abcdefg:[{"a":1}]"#).unwrap();

        assert_eq!(frame.into_payload().unwrap().value, br#"[{"a":1}]"#);
    }

    #[test]
    fn headers_without_three_colons_are_too_long() {
        let mut frame = Frame::default();
        for _ in 0..MAX_HEADER {
            frame.append(b"1").unwrap();
        }

        assert_eq!(frame.append(b"1"), Err(HeaderTooLong));
        assert_eq!(frame.scanned, MAX_HEADER);
    }
}
