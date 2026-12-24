use std::{ffi::c_void, fmt, fs::{self, File}, mem::DropGuard, ptr, slice, sync::Arc, thread::{self, JoinHandle}};
use std::{io::{self, BufWriter, Read, Seek, SeekFrom, Write}, path::{Path, PathBuf}};
use crate::common::{error::{Error, OsError, Win32ErrResExt, tagged_error}, native::NonNullHANDLE};
use windows::Win32::{
	Foundation::HANDLE,
	Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
	System::{Variant::VT_LPWSTR, Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects}},
	System::Com::{CLSCTX_ALL, CoCreateInstance, STGM_READ, CoTaskMemFree, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
		CoInitializeEx, CoUninitialize},
	Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl},
	Media::Audio::{DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED, DEVICE_STATE_NOTPRESENT,
		DEVICE_STATE_UNPLUGGED, DEVICE_STATEMASK_ALL, EDataFlow, IMMDevice, IMMDeviceCollection, IMMDeviceEnumerator,
		IMMEndpoint, MMDeviceEnumerator, eConsole, eRender, AUDIO_VOLUME_NOTIFICATION_DATA, IAudioCaptureClient, IAudioClient,
		AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR,
		AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
		WAVEFORMATEXTENSIBLE}};
use windows::core::{Interface, implement, Owned};

type VolumeNotfHandler = fn(&VolumeNotfEvent) -> Result<(), Error>;

pub fn default_device(d_type: DeviceType) -> Result<Device, OsError> {
	let d = unsafe { device_enumerator()?
		.GetDefaultAudioEndpoint(EDataFlow(d_type as _), eConsole).context("failed to get default audio endpoint")? };
	
	Device::new(d, Some(d_type))
}

pub fn devices(scope: DeviceScope, state: DeviceStates) -> Result<DeviceIter, OsError> {
	DeviceIter::new(scope, state)
}

pub struct Device {
	name: Box<str>,
	d_type: DeviceType,
	d: IMMDevice,
	volume: IAudioEndpointVolume,
	callback: Option<IAudioEndpointVolumeCallback>,
}

impl Device {
	fn new(d: IMMDevice, d_type: Option<DeviceType>) -> Result<Self, OsError> {
		unsafe {
			let store = d.OpenPropertyStore(STGM_READ).context("failed to open PropertyStore")?;
			let prop = store.GetValue(&PKEY_Device_FriendlyName).context("failed to get FriendlyName")?;
			
			assert_eq!(prop.vt(), VT_LPWSTR);
			let name = String::from_utf16_lossy(prop.Anonymous.Anonymous.Anonymous.pwszVal.as_wide()).into_boxed_str();
			
			let d_type = match d_type {
				Some(t) => t,
				None => {
					let endpoint: IMMEndpoint = d.cast().context("failed to query IMMEndpoint")?;
					let flow = endpoint.GetDataFlow().context("failed to get data flow")?;
					if flow == eRender { DeviceType::Render } else { DeviceType::Capture }
				}
			};
			let volume: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None).context("failed to activate device")?;
			
			Ok(Self { name, d_type, d, volume, callback: None })
		}
	}
	
	pub fn name(&self) -> &str { &self.name }
	
	pub fn is_render(&self) -> bool { self.d_type == DeviceType::Render }
	
	pub fn is_capture(&self) -> bool { self.d_type == DeviceType::Capture }
	
	pub fn state(&self) -> Result<DeviceState, OsError> {
		Ok(match unsafe { self.d.GetState()? } {
			DEVICE_STATE_ACTIVE => DeviceState::Active,
			DEVICE_STATE_DISABLED => DeviceState::Disabled,
			DEVICE_STATE_NOTPRESENT => DeviceState::NotPresent,
			DEVICE_STATE_UNPLUGGED => DeviceState::Unplugged,
			_ => unreachable!()
		})
	}
	
	pub fn set_mute(&self, mute: bool) -> Result<(), OsError> {
		unsafe { Ok(self.volume.SetMute(mute, ptr::null())?) }
	}
	
	pub fn get_mute(&self) -> Result<bool, OsError> {
		unsafe { Ok(self.volume.GetMute()?.as_bool()) }
	}
	
	pub fn tgl_mute(&self) -> Result<bool, OsError> {
		let state = self.get_mute()?;
		self.set_mute(!state)?;
		Ok(!state)
	}
	
	pub fn set_volume(&self, vol: i8) -> Result<(), OsError> {
		unsafe { Ok(self.volume.SetMasterVolumeLevelScalar(vol.clamp(0, 100) as f32 / 100f32, ptr::null())?) }
	}
	
	pub fn get_volume(&self) -> Result<i8, OsError> {
		unsafe { Ok((self.volume.GetMasterVolumeLevelScalar()? * 100f32).round() as i8) }
	}
	
	pub fn on_volume_update(&mut self, f: VolumeNotfHandler) -> Result<(), OsError> {
		if self.callback.is_some() {
			unimplemented!("multiple callbacks");
		}
		
		let callback: IAudioEndpointVolumeCallback = AudioEndpointVolumeCallback(f).into();
		unsafe { self.volume.RegisterControlChangeNotify(&callback)? };
		self.callback = Some(callback);
		Ok(())
	}
	
	pub fn start_recording(&self, dir: impl AsRef<Path>) -> Result<Recording, RecordingError> {
		let dir = dir.as_ref();
		if !dir.is_dir() || !dir.exists() {
			return Err(RecordingError::InvalidDirectory);
		}
		
		let ac: IAudioClient = unsafe { self.d.Activate(CLSCTX_ALL, None).context("failed to activate audio client")? };
		
		let wfx = DropGuard::new(
			unsafe { &*ac.GetMixFormat().context("failed to get mix format")? },
			|x| unsafe { CoTaskMemFree(Some(x as *const WAVEFORMATEX as *const c_void)); });
		
		unsafe { ac.Initialize(
			AUDCLNT_SHAREMODE_SHARED,
			AUDCLNT_STREAMFLAGS_EVENTCALLBACK | (self.is_render() as u32 * AUDCLNT_STREAMFLAGS_LOOPBACK),
			0,
			0,
			*wfx,
			None).context("failed to initialize audio client")?; }
		
		let file_name = make_file_name(dir, "wav");
		let wav = WavWriter::create(&file_name, wfx)?;
		
		let event = unsafe { CreateEventW(None, false, false, None).context("failed to create cancellation event")? };
		let event = unsafe { Owned::new(NonNullHANDLE::from_valid(event)) };
		
		let ac_arg = ac.into_raw() as usize;
		let event_arg = event.as_handle().0 as usize;
		
		let jh = thread::spawn(move || recording_inner(wav, ac_arg, event_arg));
		
		Ok(Recording { file_name: Some(file_name), cancel_event: event, jh: Some(jh) })
	}
}

impl fmt::Debug for Device {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Device")
			.field("name", &self.name)
			.field("type", &self.d_type)
			.finish()
	}
}

impl Drop for Device {
	fn drop(&mut self) {
		if let Some(c) = self.callback.take() {
			unsafe { self.volume.UnregisterControlChangeNotify(&c).expect("failed to unregister volume callback") };
		}
	}
}

unsafe impl Send for Device {}
unsafe impl Sync for Device {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceType {
	Render,
	Capture
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceScope {
	Render,
	Capture,
	All
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
	Active,
	Disabled,
	NotPresent,
	Unplugged
}

pub struct DeviceStates(u32);

impl DeviceStates {
	pub const ACTIVE: Self = Self(DEVICE_STATE_ACTIVE.0);
	pub const DISABLED: Self = Self(DEVICE_STATE_DISABLED.0);
	pub const NOTPRESENT: Self = Self(DEVICE_STATE_NOTPRESENT.0);
	pub const UNPLUGGED: Self = Self(DEVICE_STATE_UNPLUGGED.0);
	pub const ALL: Self = Self(DEVICE_STATEMASK_ALL);
	
	pub const ACTIVE_OR_DISABLED: Self = Self::ACTIVE.or(Self::DISABLED);
	pub const ACTIVE_OR_NOTPRESENT: Self = Self::ACTIVE.or(Self::NOTPRESENT);
	pub const ACTIVE_OR_UNPLUGGED: Self = Self::ACTIVE.or(Self::UNPLUGGED);
	pub const DISABLED_OR_NOTPRESENT: Self = Self::DISABLED.or(Self::NOTPRESENT);
	pub const DISABLED_OR_UNPLUGGED: Self = Self::DISABLED.or(Self::UNPLUGGED);
	pub const NOTPRESENT_OR_UNPLUGGED: Self = Self::NOTPRESENT.or(Self::UNPLUGGED);
	
	pub const ACTIVE_OR_DISABLED_OR_NOTPRESENT: Self = Self::ACTIVE_OR_DISABLED.or(Self::NOTPRESENT);
	pub const ACTIVE_OR_DISABLED_OR_UNPLUGGED: Self = Self::ACTIVE_OR_DISABLED.or(Self::UNPLUGGED);
	pub const ACTIVE_OR_NOTPRESENT_OR_UNPLUGGED: Self = Self::ACTIVE_OR_NOTPRESENT.or(Self::UNPLUGGED);
	pub const DISABLED_OR_NOTPRESENT_OR_UNPLUGGED: Self = Self::DISABLED_OR_NOTPRESENT.or(Self::UNPLUGGED);
	
	const fn or(self, rhs: Self) -> Self {
		Self(self.0 | rhs.0)
	}
}

pub struct DeviceIter {
	collection: Option<IMMDeviceCollection>,
	count: u32,
	index: u32,
	scope: DeviceScope,
}

impl DeviceIter {
	fn new(scope: DeviceScope, state: DeviceStates) -> Result<Self, OsError> {
		unsafe {
			let collection = device_enumerator()?
				.EnumAudioEndpoints(EDataFlow(scope as _), DEVICE_STATE(state.0))
				.context("failed to create device collection")?;
			
			let count = collection.GetCount().context("failed to get device collection count")?;
			Ok(Self { collection: (count > 0).then_some(collection), count, index: 0, scope })
		}
	}
}

impl Iterator for DeviceIter {
	type Item = Result<Device, OsError>;

	fn next(&mut self) -> Option<Self::Item> {
		if self.count == 0 {
			debug_assert!(self.collection.is_none());
			return None;
		}
		
		let collection = self.collection.as_ref().expect("collection should be Some if count > 0");
		let d_res = unsafe { collection.Item(self.index).context("failed to get collection item") };
		
		self.index += 1;
		if self.index == self.count {
			self.index = 0;
			self.count = 0;
			self.collection = None;
		}
		
		Some(d_res.and_then(|d| {
			let d_type = match self.scope {
				DeviceScope::Render => Some(DeviceType::Render),
				DeviceScope::Capture => Some(DeviceType::Capture),
				DeviceScope::All => None
			};
			Device::new(d, d_type)
		}))
	}
}

fn device_enumerator() -> Result<IMMDeviceEnumerator, OsError> {
	unsafe { CoCreateInstance(
		&MMDeviceEnumerator, None, CLSCTX_ALL).context("failed to instantiate device enumerator") }
}

pub struct VolumeNotfEvent {
	pub vol: u8,
	pub muted: bool,
	pub ctx: u128,
}

impl fmt::Debug for VolumeNotfEvent {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("VolumeNotfEvent")
			.field("vol", &self.vol)
			.field("muted", &self.muted)
			.field("ctx", &format!("{{{:?}}}", windows::core::GUID::from_u128(self.ctx)))
			.finish()
	}
}

#[implement(IAudioEndpointVolumeCallback)]
pub struct AudioEndpointVolumeCallback(VolumeNotfHandler);

impl IAudioEndpointVolumeCallback_Impl for AudioEndpointVolumeCallback_Impl {
	fn OnNotify(&self, notify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<(), windows_core::Error> {
		let n = unsafe { &*notify };
		
		let event = VolumeNotfEvent {
			vol: (n.fMasterVolume * 100f32).round() as u8,
			muted: n.bMuted.as_bool(),
			ctx: n.guidEventContext.to_u128(),
		};
		
		if let Err(err) = (self.0)(&event) {
			println!("From IAudioEndpointVolumeCallback: {err:?}"); // TODO: display with window
		}
		
		Ok(())
	}
}

pub struct Recording {
	file_name: Option<PathBuf>,
	// SAFETY: a copy of this event is shared with the recording thread.
	// Make sure to join that thread before dropping the event (same is for Drop impl).
	// TODO: use Arc<>?
	cancel_event: Owned<NonNullHANDLE>,
	jh: Option<JoinHandle<Result<(), RecordingError>>>,
}

impl Recording {
	pub fn stop_recording(mut self) -> Result<PathBuf, RecordingError> {
		unsafe { SetEvent(self.cancel_event.as_handle()).context("failed to set cancellation event")? };
		
		self.jh
			.take()
			.expect("handle should be present")
			.join()
			.expect("worker should not panic")?;
		
		Ok(self.file_name.take().expect("file_name should be present"))
	}
}

impl Drop for Recording {
	fn drop(&mut self) {
		if let Some(jh) = self.jh.take() {
			_ = unsafe { SetEvent(self.cancel_event.as_handle()) };
			_ = jh.join();
		}
	}
}

#[derive(Debug)]
pub enum RecordingError {
	InvalidDirectory,
	SizeLimitReached,
	Os(OsError),
	Io(io::Error),
}

impl fmt::Display for RecordingError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			RecordingError::InvalidDirectory => f.write_str("InvalidDirectory"),
			RecordingError::SizeLimitReached => f.write_str("SizeLimitReached"),
			RecordingError::Os(err) => err.fmt(f),
			RecordingError::Io(err) => err.fmt(f),
		}
	}
}

impl std::error::Error for RecordingError {}

impl From<OsError> for RecordingError {
	fn from(value: OsError) -> Self { Self::Os(value) }
}

impl From<io::Error> for RecordingError {
	fn from(value: io::Error) -> Self { Self::Io(value) }
}

struct WavWriter {
	initial_size: u16,
	bytes_in_frame: u16,
	data_size: u32,
	w: BufWriter<File>,
}

impl WavWriter {
	fn create<'a>(file_name: &Path, wfx: DropGuard<&'a WAVEFORMATEX, impl FnOnce(&'a WAVEFORMATEX)>) -> io::Result<Self> {
		let f = fs::OpenOptions::new()
			.create_new(true)
			.write(true)
			.open(file_name)?;
		
		let mut w = BufWriter::new(f);
		
		let fmt_chunk_size = if wfx.cbSize == 0 {
			size_of::<WAVEFORMATEX>() as u32 - 2 // write 16 instead of 18
		} else {
			size_of::<WAVEFORMATEX>() as u32 + wfx.cbSize as u32
		};
		
		let fmt_has_padd = fmt_chunk_size & 1 != 0;
		
		let f_size = 4 // WAVE
			+ 4          // fmt 
			+ 4          // fmt_size
			+ fmt_chunk_size + fmt_has_padd as u32
			+ 4          // data
			+ 4;         // data_size
		
		w.write_all(b"RIFF")?;
		w.write_all(&f_size.to_le_bytes())?;
		w.write_all(b"WAVE")?;
		w.write_all(b"fmt ")?;
		w.write_all(&fmt_chunk_size.to_le_bytes())?;
		
		let wfx_slice = unsafe { slice::from_raw_parts(*wfx as *const WAVEFORMATEX as *const u8, fmt_chunk_size as usize) };
		w.write_all(wfx_slice)?;
		if fmt_has_padd {
			w.write_all(&[0])?;
		}
		
		w.write_all(b"data")?;
		w.write_all(&[0; 4])?;
		w.flush()?;
		
		let bytes_in_frame = wfx.nChannels * (wfx.wBitsPerSample / 8);
		Ok(Self { w, initial_size: f_size as u16, bytes_in_frame, data_size: 0 })
	}
	
	fn write_data(&mut self, data: Option<*mut u8>, frames_to_read: u32) -> Result<(), RecordingError> {
		let len = frames_to_read * self.bytes_in_frame as u32;
		
		let new_size = self.data_size
			.checked_add(len)
			.filter(|&s| s.checked_add(self.initial_size as u32).is_some())
			.ok_or(RecordingError::SizeLimitReached)?;
		
		if let Some(data) = data {
			self.w.write_all(unsafe { slice::from_raw_parts(data, len as usize) })?;
		} else {
			_ = io::copy(&mut io::repeat(0).take(len as u64), &mut self.w)?;
		}
		
		self.data_size = new_size;
		Ok(())
	}
	
	fn finish(&mut self) -> Result<(), io::Error> {
		self.w.seek(SeekFrom::Start(4))?; // f_size
		self.w.write_all(&(self.data_size + self.initial_size as u32).to_le_bytes())?;
		
		self.w.seek(SeekFrom::Start(self.initial_size as u64 + 4))?; // data_size
		self.w.write_all(&self.data_size.to_le_bytes())?;
		
		self.w.seek(SeekFrom::End(0))?;
		Ok(())
	}
}

fn recording_inner(mut wav: WavWriter, ac: usize, cancel_event: usize) -> Result<(), RecordingError> {
	unsafe { CoInitializeEx(None, COINIT_MULTITHREADED | COINIT_DISABLE_OLE1DDE)
		.ok()
		.context("failed to co-initialize")? };
	
	let _uninit_guard = DropGuard::new((), |_| unsafe { CoUninitialize(); });
	
	let ac = unsafe { IAudioClient::from_raw(ac as *mut c_void) };
	let acc: IAudioCaptureClient = unsafe { ac.GetService().context("failed to get capture client service")? };
	
	let audio_event = unsafe { Owned::new(CreateEventW(None, false, false, None).context("failed to create audio event")?) };
	let cancel_event = HANDLE(cancel_event as *mut c_void);
	
	unsafe { ac.SetEventHandle(*audio_event).context("failed to set audio event")? };
	unsafe { ac.Start().context("failed to start capture client")?; }
	
	let mut stop_guard = DropGuard::new(Some(ac), |ac| { if let Some(ac) = ac { unsafe { _ = ac.Stop(); } } });
	let events = [*audio_event, cancel_event];
	
	let mut first_buffer = true;
	let mut done = false;
	
	while !done {
		let res = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
		match res.0 {
			0 => {} // new data arrived
			1 => {  // cancelled
				unsafe { stop_guard
					.take()
					.expect("client must be present")
					.Stop()
					.context("failed to stop audio client")?;
				}
				done = true;
			}
			_ => return Err(RecordingError::Os(OsError::from_thread("failed to wait for events")))
		}
		
		let mut next_packet_size = unsafe { acc.GetNextPacketSize().context("failed to get next packet size")? };
		while next_packet_size != 0 {
			let mut p_data: *mut u8 = std::ptr::null_mut();
			let mut frames_to_read = 0;
			let mut flags = 0;
			
			unsafe { acc.GetBuffer(&mut p_data, &mut frames_to_read, &mut flags, None, None).context("failed to get buffer")? };
			
			if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 && !first_buffer {
				todo!("discontinuity");
			}
			first_buffer = false;
			
			if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
				todo!("timestamp error");
			}
			
			let data = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0).then_some(p_data);
			
			let write_res = wav.write_data(data, frames_to_read);
			let release_res = unsafe { acc.ReleaseBuffer(frames_to_read)
				.map_err(|err| RecordingError::Os(OsError::new("failed to release buffer", err))) };
			
			write_res.and(release_res)?;
			next_packet_size = unsafe { acc.GetNextPacketSize().context("failed to get next packet size")? };
		}
	}
	
	let stop_res = DropGuard::dismiss(stop_guard)
		.take()
		.map(|ac| unsafe { ac.Stop().map_err(|err| OsError::new("failed to stop audio client", err).into()) })
		.unwrap_or(Ok(()));
	
	let finish_res = wav.finish().map_err(RecordingError::Io);
	
	Ok(stop_res.and(finish_res)?)
}

fn make_file_name(dir: &Path, ext: &str) -> PathBuf {
	dir.join(format!("{}.{ext}", super::make_guid().expect("TODO: replace with datetime timestamp")))
}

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


#[derive(Debug, Clone)]
pub struct Sound {
	pub(super) chunks: Arc<Chunks>,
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

pub(super) struct Chunks {
	pub(super) fmt: WAVEFORMATEXTENSIBLE,
	pub(super) data: Box<[u8]>,
}

impl fmt::Debug for Chunks {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Chunks")
			// TODO
			.finish()
	}
}

