//! Decodes AirPlay audio (AAC-ELD from mirroring, ALAC and AAC-LC from audio
//! AirPlay) to interleaved stereo f32 PCM at 44.1 kHz with AudioToolbox.

use std::ffi::c_void;

use anyhow::{Result, bail};

pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: u32 = 2;

type OSStatus = i32;
type AudioConverterRef = *mut c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct AudioStreamPacketDescription {
    start_offset: i64,
    variable_frames_in_packet: u32,
    data_byte_size: u32,
}

type InputProc = unsafe extern "C" fn(
    AudioConverterRef,
    *mut u32,
    *mut AudioBufferList,
    *mut *mut AudioStreamPacketDescription,
    *mut c_void,
) -> OSStatus;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioConverterNew(
        source: *const AudioStreamBasicDescription,
        destination: *const AudioStreamBasicDescription,
        converter: *mut AudioConverterRef,
    ) -> OSStatus;
    fn AudioConverterSetProperty(
        converter: AudioConverterRef,
        property: u32,
        size: u32,
        data: *const c_void,
    ) -> OSStatus;
    fn AudioConverterFillComplexBuffer(
        converter: AudioConverterRef,
        input: InputProc,
        user: *mut c_void,
        packets: *mut u32,
        output: *mut AudioBufferList,
        descriptions: *mut AudioStreamPacketDescription,
    ) -> OSStatus;
    fn AudioConverterReset(converter: AudioConverterRef) -> OSStatus;
    fn AudioConverterDispose(converter: AudioConverterRef) -> OSStatus;
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const FORMAT_LINEAR_PCM: u32 = fourcc(b"lpcm");
const FORMAT_AAC: u32 = fourcc(b"aac ");
const FORMAT_AAC_ELD: u32 = fourcc(b"aace");
const FORMAT_ALAC: u32 = fourcc(b"alac");
const PROPERTY_MAGIC_COOKIE: u32 = fourcc(b"dmgc");
const FLAG_FLOAT_PACKED: u32 = 1 | 8;
/// Returned by the input callback once its one packet is used up.
const NO_MORE_INPUT: OSStatus = 0x6e6f6474; // 'nodt'

/// AirPlay compression types (`ct`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Alac,
    AacLc,
    AacEld,
}

impl Codec {
    pub fn from_ct(ct: u8) -> Option<Codec> {
        match ct {
            2 => Some(Codec::Alac),
            4 => Some(Codec::AacLc),
            8 => Some(Codec::AacEld),
            _ => None,
        }
    }

    fn frames_per_packet(self) -> u32 {
        match self {
            Codec::Alac => 352,
            Codec::AacLc => 1024,
            Codec::AacEld => 480,
        }
    }

    /// The decoder's magic cookie (the streams' fixed formats, as in UxPlay's
    /// audio renderer).
    fn cookie(self) -> Vec<u8> {
        match self {
            // ALACSpecificConfig: 352 frames, 16 bit, 2 channels, 44100 Hz.
            Codec::Alac => vec![
                0x00, 0x00, 0x01, 0x60, 0x00, 0x10, 0x28, 0x0a, 0x0e, 0x02, 0x00, 0xff, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xac, 0x44,
            ],
            // AudioSpecificConfig wrapped in an ES descriptor.
            Codec::AacLc => esds(&[0x12, 0x10]),
            Codec::AacEld => esds(&[0xf8, 0xe8, 0x50, 0x00]),
        }
    }
}

/// An MPEG-4 ES descriptor carrying `asc`, the magic cookie AudioToolbox
/// takes for AAC (as ffmpeg's audiotoolbox decoder builds it).
fn esds(asc: &[u8]) -> Vec<u8> {
    fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
        let len = body.len() as u32;
        let mut out = vec![
            tag,
            0x80 | ((len >> 21) & 0x7f) as u8,
            0x80 | ((len >> 14) & 0x7f) as u8,
            0x80 | ((len >> 7) & 0x7f) as u8,
            (len & 0x7f) as u8,
        ];
        out.extend_from_slice(body);
        out
    }
    let specific = descriptor(0x05, asc);
    let mut config = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    config.extend_from_slice(&specific);
    let decoder_config = descriptor(0x04, &config);
    let mut es = vec![0, 0, 0];
    es.extend_from_slice(&decoder_config);
    es.extend_from_slice(&descriptor(0x06, &[0x02]));
    descriptor(0x03, &es)
}

pub struct Decoder {
    codec: Codec,
    converter: AudioConverterRef,
}

// The converter is used from one thread at a time (`&mut self`).
unsafe impl Send for Decoder {}

struct Input<'a> {
    packet: &'a [u8],
    description: AudioStreamPacketDescription,
    used: bool,
}

unsafe extern "C" fn supply(
    _converter: AudioConverterRef,
    packets: *mut u32,
    data: *mut AudioBufferList,
    descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus {
    // SAFETY: `user` is the `Input` passed to AudioConverterFillComplexBuffer,
    // alive for that call; the other pointers come from AudioToolbox.
    unsafe {
        let input = &mut *(user as *mut Input);
        if input.used {
            *packets = 0;
            return NO_MORE_INPUT;
        }
        input.used = true;
        *packets = 1;
        let list = &mut *data;
        list.number_buffers = 1;
        list.buffers[0].number_channels = CHANNELS;
        list.buffers[0].data_byte_size = input.packet.len() as u32;
        list.buffers[0].data = input.packet.as_ptr() as *mut c_void;
        if !descriptions.is_null() {
            *descriptions = &mut input.description;
        }
        0
    }
}

impl Decoder {
    pub fn new(codec: Codec) -> Result<Decoder> {
        let format_id = match codec {
            Codec::Alac => FORMAT_ALAC,
            Codec::AacLc => FORMAT_AAC,
            Codec::AacEld => FORMAT_AAC_ELD,
        };
        let source = AudioStreamBasicDescription {
            sample_rate: SAMPLE_RATE as f64,
            format_id,
            frames_per_packet: codec.frames_per_packet(),
            channels_per_frame: CHANNELS,
            ..Default::default()
        };
        let destination = AudioStreamBasicDescription {
            sample_rate: SAMPLE_RATE as f64,
            format_id: FORMAT_LINEAR_PCM,
            format_flags: FLAG_FLOAT_PACKED,
            bytes_per_packet: 4 * CHANNELS,
            frames_per_packet: 1,
            bytes_per_frame: 4 * CHANNELS,
            channels_per_frame: CHANNELS,
            bits_per_channel: 32,
            reserved: 0,
        };
        let mut converter: AudioConverterRef = std::ptr::null_mut();
        // SAFETY: valid descriptions and out pointer.
        let status = unsafe { AudioConverterNew(&source, &destination, &mut converter) };
        if status != 0 || converter.is_null() {
            bail!("AudioConverterNew for {codec:?} failed ({status})");
        }
        let decoder = Decoder { codec, converter };
        let cookie = codec.cookie();
        // SAFETY: the converter is valid; the cookie outlives the call.
        let status = unsafe {
            AudioConverterSetProperty(
                converter,
                PROPERTY_MAGIC_COOKIE,
                cookie.len() as u32,
                cookie.as_ptr() as *const c_void,
            )
        };
        if status != 0 {
            bail!("setting the {codec:?} magic cookie failed ({status})");
        }
        Ok(decoder)
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Decodes one packet; returns interleaved stereo samples (possibly none
    /// while the decoder primes).
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        let frames = self.codec.frames_per_packet();
        let mut out = vec![0f32; (frames * CHANNELS) as usize];
        let mut list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: CHANNELS,
                data_byte_size: (out.len() * 4) as u32,
                data: out.as_mut_ptr() as *mut c_void,
            }],
        };
        let mut input = Input {
            packet,
            description: AudioStreamPacketDescription {
                start_offset: 0,
                variable_frames_in_packet: 0,
                data_byte_size: packet.len() as u32,
            },
            used: false,
        };
        let mut produced = frames;
        // SAFETY: the converter is valid; `input` and `out` outlive the call.
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                supply,
                &mut input as *mut Input as *mut c_void,
                &mut produced,
                &mut list,
                std::ptr::null_mut(),
            )
        };
        if status != 0 && status != NO_MORE_INPUT {
            bail!("decoding {:?} failed ({status})", self.codec);
        }
        out.truncate((produced.min(frames) * CHANNELS) as usize);
        Ok(out)
    }

    /// Drops decoder state (after a flush or a gap in the stream).
    pub fn reset(&mut self) {
        // SAFETY: the converter is valid.
        unsafe {
            AudioConverterReset(self.converter);
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the converter is valid and not used after this.
        unsafe {
            AudioConverterDispose(self.converter);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esds_wraps_the_audio_specific_config() {
        let e = esds(&[0xf8, 0xe8, 0x50, 0x00]);
        assert_eq!(e[0], 0x03);
        assert!(e.windows(4).any(|w| w == [0xf8, 0xe8, 0x50, 0x00]));
        assert_eq!(&e[e.len() - 6..], &[0x06, 0x80, 0x80, 0x80, 0x01, 0x02]);
    }

    #[test]
    fn decoders_open_for_every_codec() {
        for codec in [Codec::Alac, Codec::AacLc, Codec::AacEld] {
            Decoder::new(codec).unwrap_or_else(|e| panic!("{codec:?}: {e:#}"));
        }
    }
}
