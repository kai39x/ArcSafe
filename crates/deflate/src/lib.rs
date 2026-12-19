//! Narrow adapter for raw Deflate block-boundary checkpoints. Keep the
//! internal zlib-rs API pinned; no decoder pointer or native state is serialized.
use std::io;
use zlib_rs::{
    InflateConfig, InflateFlush, ReturnCode,
    c_api::z_stream,
    inflate::{self, InflateStream},
};

pub struct Decoder {
    stream: z_stream,
}

#[derive(Debug)]
pub struct Step {
    pub consumed: usize,
    pub produced: usize,
    pub boundary: bool,
    pub unused_bits: u8,
    pub finished: bool,
}

fn checked(code: ReturnCode) -> io::Result<()> {
    if code == ReturnCode::Ok {
        Ok(())
    } else {
        Err(io::Error::other(format!("Deflate decoder: {code:?}")))
    }
}

impl Decoder {
    pub fn new(dictionary: &[u8], bits: u8, preceding_byte: u8) -> io::Result<Self> {
        if bits > 7 || dictionary.len() > 32768 {
            return Err(io::Error::other("Invalid Deflate restart window"));
        }
        let mut stream = z_stream::default();
        checked(inflate::init(
            &mut stream,
            InflateConfig { window_bits: -15 },
        ))?;
        let mut decoder = Self { stream };
        if bits != 0 {
            checked(inflate::prime(
                decoder.state(),
                i32::from(bits),
                i32::from(preceding_byte >> (8 - bits)),
            ))?;
        }
        if !dictionary.is_empty() {
            checked(inflate::set_dictionary(decoder.state(), dictionary))?;
        }
        Ok(decoder)
    }

    fn state(&mut self) -> &mut InflateStream<'_> {
        // SAFETY: init succeeded and this object exclusively owns the stream.
        // The returned borrow cannot outlive the mutable borrow of the owner.
        unsafe { InflateStream::from_stream_mut(&mut self.stream) }.expect("initialized decoder")
    }

    pub fn step(&mut self, input: &[u8], output: &mut [u8]) -> io::Result<Step> {
        let input_len = u32::try_from(input.len()).map_err(io::Error::other)?;
        let output_len = u32::try_from(output.len()).map_err(io::Error::other)?;
        self.stream.next_in = input.as_ptr();
        self.stream.avail_in = input_len;
        self.stream.next_out = output.as_mut_ptr();
        self.stream.avail_out = output_len;
        // SAFETY: the stream is initialized and both buffers live, have the
        // stated lengths and cannot alias throughout the synchronous call.
        let result = unsafe { inflate::inflate(self.state(), InflateFlush::Block) };
        let consumed = (input_len - self.stream.avail_in) as usize;
        let produced = (output_len - self.stream.avail_out) as usize;
        let flags = self.stream.data_type;
        self.stream.next_in = std::ptr::null();
        self.stream.next_out = std::ptr::null_mut();
        self.stream.avail_in = 0;
        self.stream.avail_out = 0;
        if !matches!(
            result,
            ReturnCode::Ok | ReturnCode::BufError | ReturnCode::StreamEnd
        ) {
            checked(result)?;
        }
        Ok(Step {
            consumed,
            produced,
            boundary: flags & 192 == 128,
            unused_bits: (flags & 63) as u8,
            finished: result == ReturnCode::StreamEnd,
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        inflate::end(self.state());
    }
}
