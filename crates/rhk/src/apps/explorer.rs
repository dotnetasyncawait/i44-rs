use std::{path::Path, thread, os::windows::ffi::OsStrExt};
use std::sync::{OnceLock, mpsc::{self, Sender, Receiver}};
use crate::common::error::{OsError, Win32ErrResExt, tagged_error};
use crate::input::{mods::Mods, keys::Key, hotkey::{Hotkey, Hotkey::*}};
use crate::misc::win;
use regex::regex;
use windows_core::{BSTR, GUID, Interface, w};
use windows::Win32::{
	Foundation::{HWND, ERROR_NOT_FOUND},
	System::{Variant::VARIANT},
	System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, IServiceProvider, CLSCTX_ALL,
		CoCreateInstance},
	UI::Shell::{IShellBrowser, IShellDispatch, IShellFolderViewDual, IShellWindows, IWebBrowserApp, SWC_DESKTOP, Folder2},
	UI::WindowsAndMessaging::{FindWindowExW, GetForegroundWindow},
};

pub const NAME: &str = "explorer";

static WORKER: OnceLock<Sender<Job>> = OnceLock::new();

enum Job {
	SelectedItems {
		hwnd: Option<HWND>,
		tx: Sender<Result<Box<[String]>, OsError>>
	},
	Tab {
		hwnd: Option<HWND>,
		tx: Sender<Result<String, OsError>>
	},
}

impl Job {
	fn new_selected_items(hwnd: Option<HWND>) -> (Self, Receiver<Result<Box<[String]>, OsError>>) {
		let (tx, rx) = mpsc::channel();
		(Self::SelectedItems { hwnd, tx }, rx)
	}
	
	fn new_tab(hwnd: Option<HWND>) -> (Self, Receiver<Result<String, OsError>>) {
		let (tx, rx) = mpsc::channel();
		(Self::Tab { hwnd, tx }, rx)
	}
}

unsafe impl Send for Job {}

tagged_error!(
	Error,
	ErrorKind { NotInExplorer, WindowNotFound, Os }
);

impl From<OsError> for Error {
	fn from(value: OsError) -> Self {
		Self::new_custom(ErrorKind::Os, value)
	}
}

pub fn init() {
	let (tx, rx) = mpsc::channel::<Job>();
	let _ = thread::spawn(|| worker(rx));
	WORKER.set(tx).expect("WORKER should be initialized only once");
}

pub fn open(path: impl AsRef<Path>) -> Result<(), OsError> {
	let path: Vec<u16> = path
		.as_ref()
		.as_os_str()
		.encode_wide()
		.collect();
	
	Ok(unsafe { shell()?.Open(&VARIANT::from(BSTR::from_wide(&path)))? })
}

/// Returns paths of selected items in File Explorer.
/// # Errors
/// - [ErrorKind::WindowNotFound]: no foreground window
/// - [ErrorKind::NotInExplorer]: foreground window is not File Explorer
/// - [ErrorKind::Os]: system error
pub fn selected_items() -> Result<Box<[String]>, Error> {
	let hwnd = unsafe { GetForegroundWindow() };
	let is_desktop = is_desktop(hwnd)?;
	
	let (job, promise) = Job::new_selected_items((!is_desktop).then_some(hwnd));
	get_worker().send(job).unwrap();
	
	Ok(promise.recv().unwrap()?)
}

/// Returns the path of the focused tab in File Explorer.
/// # Errors
/// - [ErrorKind::WindowNotFound]: no foreground window
/// - [ErrorKind::NotInExplorer]: foreground window is not File Explorer
/// - [ErrorKind::Os]: system error
pub fn tab_path() -> Result<String, Error> {
	let hwnd = unsafe { GetForegroundWindow() };
	let is_desktop = is_desktop(hwnd)?;
	
	let (job, promise) = Job::new_tab((!is_desktop).then_some(hwnd));
	get_worker().send(job).unwrap();
	
	Ok(promise.recv().unwrap()?)
}

fn is_desktop(hwnd: HWND) -> Result<bool, Error> {
	let class_name = win::class_of(hwnd).map_err(|err| match err.kind() {
		win::ErrorKind::InvalidHwnd => Error::new_simple(ErrorKind::WindowNotFound),
		win::ErrorKind::Os => Error::new_custom(ErrorKind::Os, unsafe { err.into_os_unchecked() }),
		_ => unreachable!("win::class_of() returned unexpected error"),
	})?;
	
	let regex = regex!("^(?:(Progman|WorkerW)|(?:Cabinet|Explore)WClass)$");
	
	match regex.captures(&class_name) {
		Some(c) => Ok(c.get(1).is_some()),
		None => Err(Error::new_simple(ErrorKind::NotInExplorer))
	}
}

fn shell() -> Result<IShellDispatch, OsError> {
	#[allow(non_upper_case_globals)]
	const CLSID_Shell: GUID = GUID::from_u128(0x13709620_C279_11CE_A49E_444553540000);
	unsafe { CoCreateInstance(&CLSID_Shell, None, CLSCTX_ALL).context("failed to instantiate Shell") }
}

fn shell_windows() -> Result<IShellWindows, OsError> {
	#[allow(non_upper_case_globals)]
	const CLSID_ShellWindows: GUID = GUID::from_u128(0x9BA05972_F6A8_11CF_A442_00A0C90A8F39);
	unsafe { CoCreateInstance(&CLSID_ShellWindows, None, CLSCTX_ALL).context("failed to instantiate ShellWindows") }
}

fn get_worker() -> &'static Sender<Job> {
	WORKER.get().expect("WORKER should be initialized")
}

fn worker(rx: Receiver<Job>) {
	unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).unwrap(); }
	
	for job in rx {
		match job {
			Job::SelectedItems { hwnd, tx } => {
				let response = match hwnd {
					Some(hwnd) => sel_items(hwnd),
					None => sel_items_desktop()
				};
				tx.send(response).unwrap();
			}
			Job::Tab { hwnd, tx } => {
				let response = match hwnd {
					Some(hwnd) => tab_path(hwnd),
					None => tab_path_desktop()
				};
				tx.send(response).unwrap();
			}
		}
	}
	
	fn sel_items(hwnd: HWND) -> Result<Box<[String]>, OsError> {
		sel_items_inner(get_focused_iwba(hwnd)?)
	}
	
	fn sel_items_desktop() -> Result<Box<[String]>, OsError> {
		sel_items_inner(get_desktop_iwba()?)
	}
	
	fn sel_items_inner(item: IWebBrowserApp) -> Result<Box<[String]>, OsError> {
		unsafe {
			let selected_items = item
				.Document().context("failed to get item Document")?
				.cast::<IShellFolderViewDual>().context("failed to query IShellFolderViewDual")?
				.SelectedItems().context("failed to get selected items")?;
		
			let count: i32 = selected_items.Count().context("failed to get selected items' count")?;
			let mut paths = Box::<[String]>::new_uninit_slice(count as usize);
			
			for i in 0..count {
				let path = selected_items
					.Item(&i.into()).context("failed to get selected item")?
					.Path().context("failed to get selected item's path")
					.and_then(|p| Ok(String::from_utf16_lossy(&p)))?;
				
				paths[i as usize].write(path);
			}
			
			Ok(paths.assume_init())
		}
	}

	fn tab_path(hwnd: HWND) -> Result<String, OsError> {
		tab_path_inner(get_focused_iwba(hwnd)?)
	}
	
	fn tab_path_desktop() -> Result<String, OsError> {
		tab_path_inner(get_desktop_iwba()?)
	}
	
	fn tab_path_inner(item: IWebBrowserApp) -> Result<String, OsError> {
		let path = unsafe {
			item
				.Document().context("failed to get item Document")?
				.cast::<IShellFolderViewDual>().context("failed to query IShellFolderViewDual")?
				.Folder().context("failed to get Folder")?
				.cast::<Folder2>().context("failed to query Folder2")?
				.Self_().context("failed to get Self")?
				.Path().context("failed to get Path")?
		};
		
		Ok(String::from_utf16_lossy(&path))
	}
	
	fn get_focused_iwba(hwnd: HWND) -> Result<IWebBrowserApp, OsError> {
		unsafe {
			let focused_tab = FindWindowExW(Some(hwnd), None, w!("ShellTabWindowClass"), None)
				.context("failed to find 'ShellTabWindowClass' control")?;
			
			let sh_windows = shell_windows()?;
			let count = sh_windows.Count().context("failed to get ShellWindows count")?;
			
			for i in 0..count {
				let item: IWebBrowserApp = sh_windows
					.Item(&i.into()).context("failed to get ShellWindows item")?
					.cast().context("failed to cast IWebBrowserApp")?;
				
				let item_hwnd = item.HWND().context("failed to get item HWND")?;
				if item_hwnd.0 != hwnd.0 as isize {
					continue;
				}
				
				let tab = item
					.cast::<IServiceProvider>().context("failed to query IServiceProvider")?
					.QueryService::<IShellBrowser>(&IShellBrowser::IID).context("failed to query IShellBrowser service")?
					.GetWindow().context("failed to get window")?;
				
				if tab == focused_tab {
					return Ok(item);
				}
			}
			
			Err(OsError::from_win32("focused tab not found", ERROR_NOT_FOUND))
		}
	}
	
	fn get_desktop_iwba() -> Result<IWebBrowserApp, OsError> {
		let i: VARIANT = (SWC_DESKTOP.0 as u32).into();
		unsafe {
			shell_windows()?
				.Item(&i).context("failed to get Desktop item")?
				.cast().context("failed to query IWebBrowserApp")
		}
	}
}


// hotkeys

pub fn focus_on_addr_bar() -> Hotkey { Remap(Mods::LA, Key::D) }
pub fn close_tab() -> Hotkey { Remap(Mods::LC, Key::W) }
pub fn next_tab() -> Hotkey { Remap(Mods::LC, Key::TAB) }
pub fn prev_tab() -> Hotkey { Remap(Mods::LCS, Key::TAB) }
pub fn new_tab() -> Hotkey { Remap(Mods::LC, Key::T) }
