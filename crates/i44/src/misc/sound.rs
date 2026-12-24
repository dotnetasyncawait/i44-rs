use std::sync::OnceLock;
use rhk::{
	common::error::OsError,
	misc::{xaudio2::{XAudio2}, audio::Sound}
};

static AUDIO: OnceLock<XAudio2> = OnceLock::new();

fn get_audio() -> &'static XAudio2 {
	AUDIO.get().expect("sound should be initialized")
}

pub fn init() {
	let audio = XAudio2::new().expect("failed to create XAudio2");
	AUDIO.set(audio).expect("sound should not be set");
}

pub fn play_vol(sound: &Sound, vol: u8) -> Result<(), OsError> {
	get_audio().play_vol(sound, vol)
}
