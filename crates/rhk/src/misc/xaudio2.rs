#![allow(non_snake_case)]

use crate::common::error::{OsError, Win32ErrResExt, tagged_error};
use std::{collections::HashMap, ffi::c_void, fmt, fs, io::{self, Read, Seek}, mem, path::Path};
use std::{sync::{Arc, Mutex, mpsc}, thread};
use windows_core::{HRESULT, Interface};
use windows::Win32::Media::Audio::{
	AudioCategory_GameEffects, WAVEFORMATEXTENSIBLE,
	XAudio2::{IXAudio2, IXAudio2MasteringVoice, IXAudio2SourceVoice, IXAudio2VoiceCallback, XAUDIO2_BUFFER,
		XAUDIO2_DEFAULT_CHANNELS, XAUDIO2_DEFAULT_FREQ_RATIO, XAUDIO2_DEFAULT_PROCESSOR, XAUDIO2_DEFAULT_SAMPLERATE,
		XAUDIO2_END_OF_STREAM}};

tagged_error!(
	ParseError,
	ParseErrorKind { NotFound, UnsupportedFormat, Io, Os }
);

impl From<io::Error> for ParseError {
	fn from(value: io::Error) -> Self {
		Self::new_custom(ParseErrorKind::Io, value)
	}
}

impl From<OsError> for ParseError {
	fn from(value: OsError) -> Self {
		Self::new_custom(ParseErrorKind::Os, value)
	}
}

pub struct XAudio2 {
	audio: IXAudio2,
	m_voice: IXAudio2MasteringVoice,
	s_voices: Arc<Mutex<HashMap<usize, Sound>>>,
	cb: ScopedVoiceCallback,
}

impl XAudio2 {
	pub fn new() -> Result<Self, OsError> {
		let mut audio: Option<IXAudio2> = None;
		unsafe { xaudio2_create(&mut audio, 0, XAUDIO2_DEFAULT_PROCESSOR)?; }
		
		let audio = audio.unwrap();
		let mut m_voice: Option<IXAudio2MasteringVoice> = None;
		
		unsafe { audio.CreateMasteringVoice(
			&mut m_voice,
			XAUDIO2_DEFAULT_CHANNELS,
			XAUDIO2_DEFAULT_SAMPLERATE,
			0, None, None, AudioCategory_GameEffects).context("failed to create mastering voice")?; }
		
		let s_voices = Arc::new(Mutex::new(HashMap::new()));
		let s_voices2 = Arc::clone(&s_voices);
		
		let (tx, rx) = mpsc::channel::<usize>();
		_ = thread::spawn(move || {
			for raw_voice in rx {
				let sound = s_voices2.lock().unwrap().remove(&raw_voice);
				if sound.is_some() {
					unsafe { IXAudio2SourceVoice::from_raw(raw_voice as *mut c_void).DestroyVoice(); }
				}
			}
		});
		
		Ok(Self { audio, m_voice: m_voice.unwrap(), s_voices, cb: VoiceCallback::new(tx) })
	}
	
	pub fn play(&self, sound: &Sound) -> Result<(), OsError> {
		self.play_inner(sound, None)
	}
	
	pub fn play_vol(&self, sound: &Sound, vol: u8) -> Result<(), OsError> {
		self.play_inner(sound, Some(vol))
	}
	
	fn play_inner(&self, sound: &Sound, vol: Option<u8>) -> Result<(), OsError> {
		let mut source: Option<IXAudio2SourceVoice> = None;
		
		unsafe { self.audio.CreateSourceVoice(
			&mut source,
			&sound.chunks.fmt.Format,
			0,
			XAUDIO2_DEFAULT_FREQ_RATIO,
			&self.cb.as_interface(), None, None).context("failed to create source voice")?; } 
		
		let source = source.unwrap();
		
		if let Some(mut vol) = vol {
			if vol > 100 { vol = 100; }
			unsafe { source.SetVolume(vol as f32 / 100f32, 0).context("failed to set volume")?; }
		}
		
		let buffer = XAUDIO2_BUFFER {
			Flags: XAUDIO2_END_OF_STREAM,
			AudioBytes: sound.chunks.data.len() as u32,
			pAudioData: sound.chunks.data.as_ptr(),
			pContext: source.as_raw(),
			..Default::default()
		};
		
		assert!(self.s_voices
			.lock()
			.unwrap()
			.insert(source.as_raw() as usize, sound.clone())
			.is_none());
		
		unsafe { source.SubmitSourceBuffer(&buffer, None).context("failed so submit source buffer")?; }
		unsafe { source.Start(0, 0).context("failed to start source voice")?; }
		
		Ok(())
	}
}

impl fmt::Debug for XAudio2 {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("XAudio2")
			// TODO
			.finish()
	}
}

impl Drop for XAudio2 {
	fn drop(&mut self) {
		let mut s_voices = self.s_voices.lock().unwrap();
		for (raw_voice, _sound) in s_voices.drain() {
			unsafe { IXAudio2SourceVoice::from_raw(raw_voice as *mut c_void).DestroyVoice(); }
		}
		unsafe { self.m_voice.DestroyVoice(); }
	}
}

unsafe impl Sync for XAudio2 {}
unsafe impl Send for XAudio2 {}

unsafe fn xaudio2_create(audio2: *mut Option<IXAudio2>, flags: u32, processor: u32) -> Result<(), OsError> {
	windows_core::link!("xaudio2_9.dll" "system"
		fn XAudio2Create(ppxaudio2: *mut *mut c_void, flags: u32, xaudio2processor: u32) -> HRESULT);
	
	unsafe { XAudio2Create(mem::transmute(audio2), flags, processor)
		.ok()
		.context("failed to create XAudio2") }
}

#[derive(Debug, Clone)]
pub struct Sound {
	chunks: Arc<Chunks>,
}

pub fn parse(path: impl AsRef<Path>) -> Result<Sound, ParseError> {
	let mut file = fs::File::open(&path).map_err(|err| match err.kind() {
		io::ErrorKind::NotFound => ParseError::new_simple(ParseErrorKind::NotFound),
		_ => err.into()
	})?;
	
	let t_size = file.metadata()?.len();
	
	// https://learn.microsoft.com/en-us/windows/win32/xaudio2/resource-interchange-file-format--riff-
	// RIFF + fSize + fType + ("fmt " + chSize + <data+padd> + "data" + chSize + <data+padd>).
	
	let mut riff = [0u8; 12];
	file.read_exact(&mut riff)?;
	
	let is_valid = 
		str::from_utf8(&riff[..4]).is_ok_and(|r| r == "RIFF") &&
		u32::from_le_bytes(riff[4..8].try_into().unwrap()) == (t_size - 8) as u32 &&
		str::from_utf8(&riff[8..12]).is_ok_and(|t| t == "WAVE");
	
	if !is_valid {
		return unsupported_format();
	}
	
	let mut fmt = &mut riff[..8];
	let fmt_chunk_size = loop {
		file.read_exact(&mut fmt)?;
		
		let type_res = str::from_utf8(&fmt[..4]);
		let size = u32::from_le_bytes(fmt[4..8].try_into().unwrap()) as usize;
		
		if !type_res.is_ok_and(|t| t == "fmt ") {
			file.seek_relative((size + (size & 1)) as i64)?;
			continue;
		}
		
		if size > size_of::<WAVEFORMATEXTENSIBLE>() {
			return unsupported_format();
		}
		
		break size;
	};
	
	let mut wave_buff = [0u8; size_of::<WAVEFORMATEXTENSIBLE>()];
	file.read_exact(&mut wave_buff[..fmt_chunk_size])?;
	let wave = unsafe { core::mem::transmute(wave_buff) };
	
	let mut data = fmt;
	let data_chunk_size = loop {
		file.read_exact(&mut data)?;	
		
		let type_res = str::from_utf8(&data[..4]);
		let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
		
		if !type_res.is_ok_and(|t| t == "data") {
			file.seek_relative((size + (size & 1)) as i64)?;
			continue;
		}
		
		break size;
	};
	
	let mut data = unsafe { Box::<[u8]>::new_uninit_slice(data_chunk_size).assume_init() };
	file.read_exact(&mut data)?;
	
	Ok(Sound { chunks: Arc::new(Chunks { fmt: wave, data }) })
}

fn unsupported_format<T>() -> Result<T, ParseError> {
	Err(ParseError::new_simple(ParseErrorKind::UnsupportedFormat))
}

struct Chunks {
	fmt: WAVEFORMATEXTENSIBLE,
	data: Box<[u8]>,
}

impl fmt::Debug for Chunks {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Chunks")
			// TODO
			.finish()
	}
}


// https://github.com/microsoft/windows-rs/issues/4668
#[repr(C)]
struct VoiceCallback {
	vtbl: *const VoiceCallback_Vtbl,
	tx: mpsc::Sender<usize>,
}

impl VoiceCallback {
	fn new(tx: mpsc::Sender<usize>) -> ScopedVoiceCallback {
		let r_cb: *mut VoiceCallback = Box::into_raw(Box::new(Self { vtbl: &VoiceCallback_Vtbl::VTABLE, tx }));
		ScopedVoiceCallback(r_cb)
	}
}

struct ScopedVoiceCallback(*mut VoiceCallback);

impl ScopedVoiceCallback {
	fn as_interface(&self) -> IXAudio2VoiceCallback {
		unsafe { IXAudio2VoiceCallback::from_raw(self.0 as *mut c_void) }
	}
}

impl Drop for ScopedVoiceCallback {
	fn drop(&mut self) {
		_ = unsafe { Box::from_raw(self.0) };
	}
}

unsafe extern "system" fn OnBufferEnd(this: *mut c_void, ctx: *mut c_void) {
	let this = unsafe { &*(this as *const VoiceCallback) };
	this.tx.send(ctx as usize).expect("receiver should be alive");
}

unsafe extern "system" fn OnVoiceProcessingPassStart(_: *mut c_void, _: u32) {}
unsafe extern "system" fn OnVoiceProcessingPassEnd(_: *mut c_void) {}
unsafe extern "system" fn OnStreamEnd(_: *mut c_void) {}
unsafe extern "system" fn OnBufferStart(_: *mut c_void, _: *mut c_void) {}
unsafe extern "system" fn OnLoopEnd(_: *mut c_void, _: *mut c_void) {}
unsafe extern "system" fn OnVoiceError(_: *mut c_void, _: *mut c_void, _: HRESULT) {}

#[repr(C)]
struct VoiceCallback_Vtbl {
	OnVoiceProcessingPassStart: unsafe extern "system" fn(*mut c_void, u32),
	OnVoiceProcessingPassEnd: unsafe extern "system" fn(*mut c_void),
	OnStreamEnd: unsafe extern "system" fn(*mut c_void),
	OnBufferStart: unsafe extern "system" fn(*mut c_void, *mut c_void),
	OnBufferEnd: unsafe extern "system" fn(*mut c_void, *mut c_void),
	OnLoopEnd: unsafe extern "system" fn(*mut c_void, *mut c_void),
	OnVoiceError: unsafe extern "system" fn(*mut c_void, *mut c_void, HRESULT)
}

impl VoiceCallback_Vtbl {
	const VTABLE: Self = Self {
		OnVoiceProcessingPassStart, OnVoiceProcessingPassEnd, OnStreamEnd, OnBufferStart, OnBufferEnd, OnLoopEnd, OnVoiceError
	};
}