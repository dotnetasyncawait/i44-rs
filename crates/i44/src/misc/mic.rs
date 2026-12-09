use std::{env, sync::{OnceLock, atomic::{AtomicBool, AtomicU8, Ordering}}, process::Command};
use rhk::misc::audio::{self, Device, DeviceType, VolumeNotfEvent};
use rhk::{common::error::{Error, OsError, OK}, tray_icon::{TrayIcon, IconEvent}};
use super::sound::{self, Sound};

static MIC: OnceLock<Device> = OnceLock::new();
static ICON: OnceLock<TrayIcon> = OnceLock::new();
static SOUNDS: OnceLock<[Sound; 2]> = OnceLock::new();

static MUTED: AtomicBool = AtomicBool::new(false);
static VOLUME: AtomicU8 = AtomicU8::new(0);

static MIC_DISP_NAME: &str = "FIFINE K670";

pub fn init() {
	const NAME: &str = "Microphone (FIFINE K670 Microphone)";
	
	let mut mic = audio::default_device(DeviceType::Capture).expect("failed to get mic");
	assert!(mic.name() == NAME, "wrong default mic");
	
	let vol = mic.get_volume().expect("failed to get mic volume") as u8;
	VOLUME.store(vol, Ordering::Relaxed);
	
	let mut dir = env::current_dir().expect("failed to get current dir");
	dir.push("media");
	
	let icon = rhk::icon_builder()
		.add(dir.join("greenMic.ico"), format!("{MIC_DISP_NAME} ({vol}%)")).expect("failed to add green icon")
		.add(dir.join("redMic.ico"),   format!("{MIC_DISP_NAME} ({vol}%) 🔇")).expect("failed to add red icon")
		.handler(icon_handler)
		.build()
		.expect("failed to build mic icon");
	
	let muted = mic.get_mute().unwrap();
	icon.display(muted as _).expect("failed to display icon");
	
	MUTED.store(muted, Ordering::Relaxed);
	ICON.set(icon).expect("ICON should not be set");
	
	mic.on_volume_update(volume_handler).expect("failed to add volume handler");
	MIC.set(mic).expect("MIC should not be set");
	
	let sounds = [
		sound::parse(dir.join("Windows Hardware Insert.wav")).expect("failed to parse sound 1"),
		sound::parse(dir.join("Windows Hardware Fail.wav")).expect("failed to parse sound 2"),
	];
	
	SOUNDS.set(sounds).expect("sounds should not be set");
}

pub fn tgl_mute() -> Result<bool, OsError> {
	get_mic().tgl_mute()
}

fn get_mic() -> &'static Device {
	MIC.get().expect("MIC should be initialized")
}

fn get_icon() -> &'static TrayIcon {
	ICON.get().expect("ICON should be initialized")
}

fn get_sounds() -> &'static [Sound; 2] {
	SOUNDS.get().expect("SOUNDS should be initialized")
}

fn icon_handler(_: &TrayIcon, event: IconEvent) -> Result<(), Error> {
	match event {
		IconEvent::LClick => Ok(_ = tgl_mute()?),
		IconEvent::RClick => { Command::new("control").arg("mmsys.cpl,,1").spawn()?; OK },
		IconEvent::DClick => OK,
	}
}

fn volume_handler(event: &VolumeNotfEvent) -> Result<(), Error> {
	let icon = get_icon();
	
	let vol = event.vol;
	let muted = event.muted;
	
	if VOLUME.swap(vol, Ordering::Relaxed) != vol {
		icon.update_tip(0, format!("{MIC_DISP_NAME} ({vol}%)"))?;
		icon.update_tip(1, format!("{MIC_DISP_NAME} ({vol}%) 🔇"))?;
	}
	
	if MUTED.swap(muted, Ordering::Relaxed) != muted {
		let index = muted as usize;
		icon.display(index)?;
		sound::play_vol(&get_sounds()[index], 50)?;
	}
	
	OK
}
