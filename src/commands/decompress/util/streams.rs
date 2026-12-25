//! One reader for a compressed file that holds several streams. pbzip2, pigz, bgzip and
//! `cat` write such files, and the command-line tools decode all of the streams as one file.
use super::{check_cancel, CHUNK};
use std::{
    fmt,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::AtomicBool,
};
use xz2::stream::{Action, Status, Stream as LzmaStream};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Codec {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl Codec {
    fn begins(self, bytes: &[u8]) -> bool {
        match self {
            Self::Gzip => bytes.starts_with(&[0x1F, 0x8B]),
            Self::Bzip2 => bytes.starts_with(b"BZh"),
            Self::Xz => bytes.starts_with(&[0xFD, 0x37, 0x7A, 0x58]),
            // The second pattern is a skippable frame, which carries no content.
            Self::Zstd => matches!(
                bytes,
                [0x28, 0xB5, 0x2F, 0xFD] | [0x50..=0x5F, 0x2A, 0x4D, 0x18]
            ),
        }
    }
}

/// The streams were complete and intact, but something else follows them.
#[derive(Debug)]
struct TrailingData;

impl fmt::Display for TrailingData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown data follows the compressed content, so the file may be damaged")
    }
}

impl std::error::Error for TrailingData {}

pub(crate) fn is_trailing_data(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|error| error.is::<TrailingData>())
}

/// Told how many bytes of the compressed file have been read.
pub(crate) type OnRead<'a> = &'a dyn Fn(u64);

/// Checks for cancellation while a decoder consumes input without producing output.
struct CancelableFile<'a> {
    file: File,
    cancel: Option<&'a AtomicBool>,
    read: u64,
    on_read: Option<OnRead<'a>>,
}

impl Read for CancelableFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Not `Interrupted`: decoders and `read_exact` retry that error forever.
        check_cancel(self.cancel).map_err(|_| io::Error::other("Extraction cancelled"))?;
        let read = self.file.read(buf)?;
        self.read += read as u64;
        if let Some(on_read) = self.on_read {
            on_read(self.read);
        }
        Ok(read)
    }
}

impl Seek for CancelableFile<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

type Input<'a> = BufReader<CancelableFile<'a>>;

/// Decodes exactly one stream. `read` returns `Ok(0)` only after its checksum was verified.
enum Decoder<'a> {
    Gzip(flate2::bufread::GzDecoder<Input<'a>>),
    Bzip2(bzip2::bufread::BzDecoder<Input<'a>>),
    Xz(XzDecoder<'a>),
    Zstd(zstd::stream::read::Decoder<'static, Input<'a>>),
}

impl<'a> Decoder<'a> {
    fn new(codec: Codec, input: Input<'a>) -> io::Result<Self> {
        Ok(match codec {
            Codec::Gzip => Self::Gzip(flate2::bufread::GzDecoder::new(input)),
            Codec::Bzip2 => Self::Bzip2(bzip2::bufread::BzDecoder::new(input)),
            Codec::Xz => Self::Xz(XzDecoder {
                input,
                stream: LzmaStream::new_stream_decoder(u64::MAX, 0)?,
                ended: false,
            }),
            Codec::Zstd => {
                Self::Zstd(zstd::stream::read::Decoder::with_buffer(input)?.single_frame())
            }
        })
    }

    fn into_input(self) -> Input<'a> {
        match self {
            Self::Gzip(decoder) => decoder.into_inner(),
            Self::Bzip2(decoder) => decoder.into_inner(),
            Self::Xz(decoder) => decoder.input,
            Self::Zstd(decoder) => decoder.into_inner(),
        }
    }
}

impl Read for Decoder<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(decoder) => decoder.read(buf),
            Self::Bzip2(decoder) => decoder.read(buf),
            Self::Xz(decoder) => decoder.read(buf),
            Self::Zstd(decoder) => decoder.read(buf),
        }
    }
}

/// The reader in `xz2` reports data after a stream as corruption of that stream.
struct XzDecoder<'a> {
    input: Input<'a>,
    stream: LzmaStream,
    ended: bool,
}

impl Read for XzDecoder<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while !self.ended {
            let input = self.input.fill_buf()?;
            let at_end = input.is_empty();
            let (before_in, before_out) = (self.stream.total_in(), self.stream.total_out());
            let status = self.stream.process(input, buf, Action::Run)?;
            let consumed = (self.stream.total_in() - before_in) as usize;
            let written = (self.stream.total_out() - before_out) as usize;
            self.input.consume(consumed);
            self.ended = status == Status::StreamEnd;
            if written > 0 {
                return Ok(written);
            }
            if !self.ended && consumed == 0 {
                return Err(if at_end {
                    io::ErrorKind::UnexpectedEof.into()
                } else {
                    io::Error::new(io::ErrorKind::InvalidData, "corrupt xz stream")
                });
            }
        }
        Ok(0)
    }
}

pub(crate) struct AllStreams<'a> {
    codec: Codec,
    current: Option<Decoder<'a>>,
}

impl<'a> AllStreams<'a> {
    pub(crate) fn open(
        path: &Path,
        codec: Codec,
        cancel: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        Self::open_observed(path, codec, cancel, None)
    }

    pub(crate) fn open_observed(
        path: &Path,
        codec: Codec,
        cancel: Option<&'a AtomicBool>,
        on_read: Option<OnRead<'a>>,
    ) -> io::Result<Self> {
        let file = CancelableFile {
            file: crate::fs_utils::open_regular_file_nofollow(path)?,
            cancel,
            read: 0,
            on_read,
        };
        let input = BufReader::with_capacity(CHUNK, file);
        Ok(Self {
            codec,
            current: Some(Decoder::new(codec, input)?),
        })
    }

    /// Finds the next stream. Zeros may follow a stream, as on tapes and disk images.
    fn next_stream(&self, mut input: Input<'a>) -> io::Result<Option<Decoder<'a>>> {
        loop {
            let buffered = input.fill_buf()?;
            if buffered.is_empty() {
                return Ok(None);
            }
            let zeros = buffered.iter().take_while(|byte| **byte == 0).count();
            if zeros == 0 {
                break;
            }
            input.consume(zeros);
        }
        let mut magic = Vec::with_capacity(4);
        input.by_ref().take(4).read_to_end(&mut magic)?;
        if !self.codec.begins(&magic) {
            return Err(io::Error::other(TrailingData));
        }
        input.seek_relative(-(magic.len() as i64))?;
        Decoder::new(self.codec, input).map(Some)
    }
}

impl Read for AllStreams<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while let Some(decoder) = self.current.as_mut() {
            let read = decoder.read(buf)?;
            if read > 0 {
                return Ok(read);
            }
            if let Some(ended) = self.current.take() {
                self.current = self.next_stream(ended.into_input())?;
            }
        }
        Ok(0)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        io::Write,
        sync::atomic::{AtomicU32, Ordering},
    };

    pub(crate) const CODECS: [Codec; 4] = [Codec::Gzip, Codec::Bzip2, Codec::Xz, Codec::Zstd];

    pub(crate) fn encode(codec: Codec, content: &[u8]) -> Vec<u8> {
        match codec {
            Codec::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                encoder.write_all(content).unwrap();
                encoder.finish().unwrap()
            }
            Codec::Bzip2 => {
                let mut encoder =
                    bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
                encoder.write_all(content).unwrap();
                encoder.finish().unwrap()
            }
            Codec::Xz => {
                let mut encoder = xz2::write::XzEncoder::new(Vec::new(), 1);
                encoder.write_all(content).unwrap();
                encoder.finish().unwrap()
            }
            Codec::Zstd => {
                let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
                encoder.include_checksum(true).unwrap();
                encoder.write_all(content).unwrap();
                encoder.finish().unwrap()
            }
        }
    }

    fn decode(
        codec: Codec,
        file: &[u8],
        cancel: Option<&AtomicBool>,
    ) -> (Vec<u8>, io::Result<usize>) {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "browsey-streams-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, file).unwrap();
        let mut decoded = Vec::new();
        let result =
            AllStreams::open(&path, codec, cancel).and_then(|mut s| s.read_to_end(&mut decoded));
        std::fs::remove_file(path).unwrap();
        (decoded, result)
    }

    #[test]
    fn an_observer_follows_the_compressed_file_to_its_end() {
        for codec in CODECS {
            let bytes = encode(codec, &vec![7; 3 * CHUNK]);
            let path = std::env::temp_dir()
                .join(format!("browsey-observed-{codec:?}-{}", std::process::id()));
            std::fs::write(&path, &bytes).unwrap();
            let seen = std::cell::Cell::new(0);
            let on_read = |read| seen.set(read);
            let copied = AllStreams::open_observed(&path, codec, None, Some(&on_read))
                .and_then(|mut streams| io::copy(&mut streams, &mut io::sink()));
            std::fs::remove_file(&path).unwrap();
            assert_eq!(copied.unwrap(), 3 * CHUNK as u64);
            assert_eq!(seen.get(), bytes.len() as u64, "{codec:?}");
        }
    }

    #[test]
    fn every_codec_decodes_all_streams_with_zero_padding() {
        for codec in CODECS {
            let first = encode(codec, b"first ");
            let second = encode(codec, b"second");
            let empty = encode(codec, b"");
            for padding in [0, 1, 4, 1000] {
                let file = [
                    first.as_slice(),
                    empty.as_slice(),
                    second.as_slice(),
                    &vec![0; padding],
                ]
                .concat();
                let (decoded, result) = decode(codec, &file, None);
                result.unwrap_or_else(|error| panic!("{codec:?} padding {padding}: {error}"));
                assert_eq!(decoded, b"first second", "{codec:?} padding {padding}");
            }
        }
    }

    #[test]
    fn zstd_skippable_frames_between_streams_are_not_content() {
        let skippable = [0x5A, 0x2A, 0x4D, 0x18, 3, 0, 0, 0, 1, 2, 3];
        let file = [
            encode(Codec::Zstd, b"first ").as_slice(),
            &skippable,
            encode(Codec::Zstd, b"second").as_slice(),
        ]
        .concat();
        let (decoded, result) = decode(Codec::Zstd, &file, None);
        result.unwrap();
        assert_eq!(decoded, b"first second");
    }

    #[test]
    fn other_trailing_data_is_told_apart_from_damaged_streams() {
        for codec in CODECS {
            let stream = encode(codec, b"content");
            let (decoded, result) =
                decode(codec, &[stream.as_slice(), b"signature"].concat(), None);
            assert_eq!(decoded, b"content", "{codec:?}");
            assert!(is_trailing_data(&result.unwrap_err()), "{codec:?}");

            for damaged in [
                stream[..stream.len() - 1].to_vec(),
                [stream.as_slice(), &stream[..stream.len() - 1]].concat(),
            ] {
                let error = decode(codec, &damaged, None).1.unwrap_err();
                assert!(!is_trailing_data(&error), "{codec:?}: {error}");
            }
        }
    }

    #[test]
    fn a_wrong_checksum_is_an_error_in_every_codec() {
        for codec in CODECS {
            let good = encode(codec, b"content");
            // The last byte of a bzip2 stream can hold padding bits, which nothing checks.
            for index in good.len() - 5..good.len() - 1 {
                let mut damaged = good.clone();
                damaged[index] ^= 0x10;
                assert!(
                    decode(codec, &damaged, None).1.is_err(),
                    "{codec:?} {index}"
                );
            }
        }
    }

    #[test]
    fn cancellation_stops_decoding_with_a_terminal_error() {
        let cancel = AtomicBool::new(true);
        for codec in CODECS {
            let error = decode(codec, &encode(codec, b"content"), Some(&cancel))
                .1
                .unwrap_err();
            assert_ne!(error.kind(), io::ErrorKind::Interrupted);
            assert!(
                error.to_string().contains("cancelled"),
                "{codec:?}: {error}"
            );
        }
    }
}
