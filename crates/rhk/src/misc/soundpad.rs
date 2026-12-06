use std::sync::{Mutex, MutexGuard, OnceLock};
use windows_core::{Owned, w};
use windows::Win32::{
	Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE},
	Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING, ReadFile, WriteFile},
	System::Pipes::{PIPE_READMODE_MESSAGE, PeekNamedPipe, SetNamedPipeHandleState}};
use crate::common::error::{OsError, SimpleError, Win32ErrExt, tagged_error};

static INSTANCE: OnceLock<Mutex<Soundpad>> = OnceLock::new();

struct Soundpad {
	pipe: Option<Owned<HANDLE>>
}

unsafe impl Send for Soundpad {}

tagged_error!(
	Error,
	ErrorKind {
		PipeNotFound,
		PipeDisconnected,
		InvalidIndex,
		AlreadyRecordingMic,
		AlreadyRecordingSpeakers,
		Unspecified,
		Os,
	}
);

impl Error {
	pub fn os(&self) -> Option<&OsError> { self.extra() }
	pub fn into_os(self) -> Result<OsError, Self> { self.into_extra() }
	pub unsafe fn os_unchecked(&self) -> &OsError { unsafe { self.extra_unchecked() } }
	pub unsafe fn into_os_unchecked(self) -> OsError { unsafe { self.into_extra_unchecked() } }
}

pub fn play(index: u32) -> Result<(), Error> {
	play_in(index, true, true)
}

pub fn play_in(index: u32, speakers: bool, mic: bool) -> Result<(), Error> {
	let r = send_command(format!("DoPlaySound({index}, {speakers}, {mic})"))?;
	match get_status_code(&r) {
		200 => Ok(()),
		204 => Err(Error::new_simple(ErrorKind::InvalidIndex)),
		_ => Err(get_unspec_err(&r))
	}
}

pub fn stop() -> Result<(), Error> {
	Ok(_ = send_command("DoStopSound()")?) // is always R-200?
}

pub fn start_rec() -> Result<(), Error> {
	Ok(_ = send_command("DoStartRecording()")?) // is always R-200?
}

pub fn stop_rec() -> Result<(), Error> {
	Ok(_ = send_command("DoStopRecording()")?) // is always R-200?
}

pub fn start_rec_mic() -> Result<(), Error> {
	let r = send_command("DoStartRecordingMicrophone")?;
	match get_status_code(&r) {
		200 => Ok(()),
		409 => Err(Error::new_simple(ErrorKind::AlreadyRecordingSpeakers)),
		_ => Err(get_unspec_err(&r))
	}
}

pub fn start_rec_speakers() -> Result<(), Error> {
	let r = send_command("DoStartRecordingSpeakers")?;
	match get_status_code(&r) {
		200 => Ok(()),
		409 => Err(Error::new_simple(ErrorKind::AlreadyRecordingMic)),
		_ => Err(get_unspec_err(&r))
	}
}

pub fn is_trial() -> Result<bool, Error> {
	Ok(send_command("IsTrial()")?[0] == b'1')
}

fn send_command(cmd: impl AsRef<str>) -> Result<Vec<u8>, Error> {
	let mut sp = get_or_connect()?;
	let pipe = unsafe { *sp.pipe.as_deref().unwrap_unchecked() };
	
	if let Err(err) = unsafe { WriteFile(pipe, Some(cmd.as_ref().as_bytes()), None, None) } {
		_ = sp.pipe.take();
		return Err(get_error(err, "failed to write pipe"));
	}
	
	let mut buf = [0u8; 32];
	let mut response = Vec::new();
	let mut read = 0;
	
	loop {
		let done = match unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut read), None ) } {
			Ok(_) => true,
			Err(err) => if err.as_win32() == ERROR_MORE_DATA {
				false
			} else {
				_ = sp.pipe.take();
				return Err(get_error(err, "failed to read pipe"));
			}
		};
		
		response.extend_from_slice(&buf[..read as usize]);
		if done { break; }
	}
	
	Ok(response)
}

fn get_or_connect() -> Result<MutexGuard<'static, Soundpad>, Error> {
	let mut inst = INSTANCE
		.get_or_init(|| Mutex::new(Soundpad { pipe: None }))
		.lock()
		.unwrap();
	
	if let Some(&pipe) = inst.pipe.as_deref() {
		match unsafe { PeekNamedPipe(pipe, None, 0, None, None, None) } {
			Ok(_) => return Ok(inst),
			Err(err) => {
				inst.pipe = None;
				if err.as_win32() != ERROR_PIPE_NOT_CONNECTED {
					return Err(get_error(err, "failed to peek pipe"))
				}
				// Soundpad has been closed since the last time we had connected.
				// Continue below and try to re-connect in case if the app is re-launched.
			}
		}
	}
	
	// TODO: handle ERROR_PIPE_BUSY and call WaitNamedPipe in a loop
	
	let res = unsafe { CreateFileW(
		w!(r"\\.\pipe\sp_remote_control"),
		(GENERIC_READ | GENERIC_WRITE).0,
		FILE_SHARE_MODE(0),
		None,
		OPEN_EXISTING,
		FILE_FLAGS_AND_ATTRIBUTES(0), None)
	};
	
	match res {
		Ok(h) => {
			let h = unsafe { Owned::new(h) };
			if let Err(err) = unsafe { SetNamedPipeHandleState(*h, Some(&PIPE_READMODE_MESSAGE), None, None) } {
				Err(get_error(err, "failed to set pipe state"))
			} else {
				inst.pipe = Some(h);
				Ok(inst)
			}
		}
		Err(err) => Err(get_error(err, "failed to connect to pipe"))
	}
}

fn get_error(err: windows_core::Error, ctx: &'static str) -> Error {
	match err.as_win32() {
		ERROR_FILE_NOT_FOUND => Error::new_simple(ErrorKind::PipeNotFound),
		ERROR_PIPE_NOT_CONNECTED => Error::new_simple(ErrorKind::PipeDisconnected),
		_ => Error::new_custom(ErrorKind::Os, OsError::new(ctx, err))
	}
}

fn get_status_code(r: &[u8]) -> u32 {
	(r[2] - b'0') as u32 * 100 + 
	(r[3] - b'0') as u32 * 10 +
	(r[4] - b'0') as u32
}

fn get_string(r: &[u8]) -> String {
	// SAFETY: Soundpad returns valid UTF-8 strings
	String::from(unsafe { str::from_utf8_unchecked(&r) })
}

fn get_unspec_err(r: &[u8]) -> Error {
	Error::new_custom(ErrorKind::Unspecified, SimpleError::new(get_string(r)))
}
