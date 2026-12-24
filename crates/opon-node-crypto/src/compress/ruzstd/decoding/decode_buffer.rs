//! The decoded data as far back as matches may reach. Not from `ruzstd`.

use std::io::Read;

use super::errors::DecodeBufferError;

pub struct DecodeBuffer {
    /// The history, and behind it, from `fresh` on, what is not yet given out.
    buffer: Vec<u8>,
    fresh: usize,
    pub dict_content: Vec<u8>,
    pub window_size: usize,
    /// Bytes dropped from the front of `buffer` so far.
    dropped: u64,
}

impl DecodeBuffer {
    pub fn new(window_size: usize) -> Self {
        DecodeBuffer {
            buffer: Vec::new(),
            fresh: 0,
            dict_content: Vec::new(),
            window_size,
            dropped: 0,
        }
    }

    pub fn reset(&mut self, window_size: usize) {
        self.window_size = window_size;
        self.buffer.clear();
        self.fresh = 0;
        self.dict_content.clear();
        self.dropped = 0;
    }

    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// What was decoded since the last call. Also forgets what is too old, now
    /// and then, so that every byte is moved once at most on average.
    pub fn take_fresh(&mut self) -> &[u8] {
        let keep = self.window_size.max(1 << 16);
        if self.fresh > 2 * keep {
            let old = self.fresh - keep;
            self.buffer.drain(..old);
            self.fresh = keep;
            self.dropped += old as u64;
        }
        let from = std::mem::replace(&mut self.fresh, self.buffer.len());
        &self.buffer[from..]
    }

    pub fn extend_and_fill(&mut self, byte: u8, length: usize) {
        self.buffer.resize(self.buffer.len() + length, byte);
    }

    pub fn extend_from_reader(
        &mut self,
        mut from: impl Read,
        length: usize,
    ) -> std::io::Result<()> {
        let at = self.buffer.len();
        self.buffer.resize(at + length, 0);
        from.read_exact(&mut self.buffer[at..])
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    /// Appends `length` bytes from `offset` bytes back, which may overlap with
    /// what is being appended.
    pub fn repeat(&mut self, offset: usize, mut length: usize) -> Result<(), DecodeBufferError> {
        let len = self.buffer.len();
        if offset > len {
            length = self.repeat_from_dictionary(offset, length)?;
        }
        if length == 0 {
            return Ok(());
        }
        let len = self.buffer.len();
        if offset == 0 {
            return Err(DecodeBufferError::OffsetTooBig {
                offset,
                buf_len: len,
            });
        }
        let start = len - offset;
        if length <= offset {
            self.buffer.extend_from_within(start..start + length);
            return Ok(());
        }
        // What is there repeats with period `offset`, so ever more can be copied.
        let end = len + length;
        self.buffer.reserve(length);
        while self.buffer.len() < end {
            let have = self.buffer.len() - start;
            let n = have.min(end - self.buffer.len());
            self.buffer.extend_from_within(start..start + n);
        }
        Ok(())
    }

    /// Copies the part that lies in the dictionary, and returns how much of the
    /// match is left; that is at the same offset, now in the buffer.
    #[cold]
    fn repeat_from_dictionary(
        &mut self,
        offset: usize,
        length: usize,
    ) -> Result<usize, DecodeBufferError> {
        let len = self.buffer.len();
        let back = offset - len;
        // The dictionary is out of reach once a window of output lies between.
        if self.dropped != 0 || len > self.window_size {
            return Err(DecodeBufferError::OffsetTooBig {
                offset,
                buf_len: len,
            });
        }
        let Some(from) = self.dict_content.len().checked_sub(back) else {
            return Err(DecodeBufferError::NotEnoughBytesInDictionary {
                got: self.dict_content.len(),
                need: back,
            });
        };
        let n = length.min(back);
        self.buffer
            .extend_from_slice(&self.dict_content[from..from + n]);
        Ok(length - n)
    }
}
