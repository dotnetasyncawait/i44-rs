#![allow(non_snake_case)]

use crate::common::error::{OsError, Win32ErrResExt};
use std::{collections::HashMap, ffi::c_void, fmt, mem};
use std::{sync::{Arc, Mutex, mpsc}, thread};
use windows_core::{HRESULT, Interface};
use windows::Win32::Media::Audio::{
	AudioCategory_GameEffects,
	XAudio2::{IXAudio2, IXAudio2MasteringVoice, IXAudio2SourceVoice, IXAudio2VoiceCallback, XAUDIO2_BUFFER,
		XAUDIO2_DEFAULT_CHANNELS, XAUDIO2_DEFAULT_FREQ_RATIO, XAUDIO2_DEFAULT_PROCESSOR, XAUDIO2_DEFAULT_SAMPLERATE,
		XAUDIO2_END_OF_STREAM}};
use super::audio::Sound;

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