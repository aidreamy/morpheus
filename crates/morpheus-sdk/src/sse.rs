//! Framing shared by the HTTP clients that consume Server-Sent Events.

#[derive(Debug)]
pub struct FrameBuffer {
    pending: Vec<u8>,
    limit: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("event frame exceeds size limit")]
pub struct FrameTooLarge;

impl FrameBuffer {
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            pending: Vec::new(),
            limit,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.pending.extend_from_slice(chunk);
    }

    /// Extract a complete frame, retaining any partial frame across chunks.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, FrameTooLarge> {
        let boundary = self.pending.iter().enumerate().find_map(|(i, _)| {
            let remaining = &self.pending[i..];
            if remaining.starts_with(b"\n\n") {
                Some((i, 2))
            } else if remaining.starts_with(b"\r\n\r\n") {
                Some((i, 4))
            } else {
                None
            }
        });
        if let Some((end, separator)) = boundary {
            if end > self.limit {
                return Err(FrameTooLarge);
            }
            let mut frame: Vec<_> = self.pending.drain(..end + separator).collect();
            frame.truncate(end);
            Ok(Some(frame))
        } else {
            let separator_prefix = [b"\r\n\r".as_slice(), b"\r\n", b"\r", b"\n"]
                .into_iter()
                .find(|prefix| self.pending.ends_with(prefix))
                .map_or(0, <[u8]>::len);
            if self.pending.len() - separator_prefix > self.limit {
                Err(FrameTooLarge)
            } else {
                Ok(None)
            }
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Join the `data:` lines of one frame, ignoring comment and metadata lines.
pub fn data(frame: &str) -> String {
    frame
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_limit_applies_to_complete_and_incomplete_frames() {
        let mut frames = FrameBuffer::new(7);
        frames.push(b"data: 1\n\ndata: 22\n\n");
        assert_eq!(
            frames.next_frame().unwrap().as_deref(),
            Some(&b"data: 1"[..])
        );
        assert!(frames.next_frame().is_err());

        let mut frames = FrameBuffer::new(7);
        frames.push(b"data: 22");
        assert!(frames.next_frame().is_err());

        let mut frames = FrameBuffer::new(7);
        frames.push(b"data: 1\r\n\r");
        assert!(frames.next_frame().unwrap().is_none());
        frames.push(b"\n");
        assert_eq!(
            frames.next_frame().unwrap().as_deref(),
            Some(&b"data: 1"[..])
        );
    }
}
