use std::{env, fs, io, path::{Path, PathBuf}, process::Command};

fn main() {
	copy_media_dir();
	build_and_embed_rc();
}

fn copy_media_dir() {
	let dst = PathBuf::from(env::var("OUT_DIR").unwrap())
		.ancestors()
		.find(|&p| p.file_name().is_some_and(|f| f == "build"))
		.and_then(|p| p.parent())
		.unwrap()
		.join("media");
	
	let src = "../../media";
	println!("cargo::rerun-if-changed={src}");
	
	if let Err(err) = fs::remove_dir_all(&dst) && err.kind() != io::ErrorKind::NotFound {
		panic!("failed to remove dst dir '{}': {err}", dst.display());
	}
	
	copy_dir(src, dst);
}

fn copy_dir(src_dir: impl Into<PathBuf>, dst_dir: impl Into<PathBuf>) {
	let mut dirs = vec![(src_dir.into(), dst_dir.into())];
	
	while let Some((src_dir, dst_dir)) = dirs.pop() {
		if let Err(err) = fs::create_dir(&dst_dir) && err.kind() != io::ErrorKind::AlreadyExists {
			panic!("failed to create dst dir '{}': {err}", dst_dir.display());
		}
		
		for item in fs::read_dir(src_dir).unwrap().map(|d| d.unwrap()) {
			let src = item.path();
			let dst = dst_dir.join(item.file_name());
			
			if item.file_type().unwrap().is_dir() {
				dirs.push((src, dst));
			} else {
				fs::copy(src, dst).unwrap();
			}
		}
	}
}

fn build_and_embed_rc() {
	assert!(env::var_os("CARGO_CFG_WINDOWS").is_some());
	assert_eq!(Ok("msvc"), env::var("CARGO_CFG_TARGET_ENV").as_deref());
	
	let out = PathBuf::from(env::var("OUT_DIR").unwrap());
	let manifest_path = out.join("app.manifest");
	
	build_manifest(&manifest_path);
	build_rc(&manifest_path, &out.join("app.rc"));
	
	println!("cargo::rustc-link-arg-bins={}", out.join("app.res").display());
}

fn build_manifest(manifest_path: &Path) {
	let is_uia = env::var_os("CARGO_FEATURE_UIA").is_some();
	
	let manifest = format!(r#"
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
	<compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
		<application>
			<!-- Windows 10 and Windows 11 -->
			<supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}" />
		</application>
	</compatibility>
	
	<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
		<security>
			<requestedPrivileges>
				<requestedExecutionLevel level="asInvoker" uiAccess="{is_uia}"/>
			</requestedPrivileges>
		</security>
	</trustInfo>
</assembly>
"#);
	
	fs::write(manifest_path, manifest).unwrap();
}

fn build_rc(manifest_path: &Path, rc_path: &Path) {
	let rc = format!(r#"
1 ICON "../../media/default.ico"
1 24 "{}"
"#, manifest_path.display().to_string().replace('\\', "/"));
	
	fs::write(rc_path, rc).unwrap();
	
	Command::new(rc_exe_path())
		.arg(rc_path)
		.status()
		.unwrap();
}

fn rc_exe_path() -> PathBuf {
	use std::{ffi::OsString, str};
	use std::os::windows::ffi::OsStringExt;
	use windows::core::w;
	use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY};
	
	let mut required = 0;
	let subkey = w!(r"SOFTWARE\Microsoft\Windows Kits\Installed Roots");
	let value = w!("KitsRoot10");
	
	unsafe { RegGetValueW(
		HKEY_LOCAL_MACHINE,
		subkey,
		value,
		RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY,
		None,
		None,
		Some(&mut required)) }.ok().unwrap();
	
	let mut buf = vec![0u16; required.div_ceil(2) as usize];
	
	unsafe { RegGetValueW(
		HKEY_LOCAL_MACHINE,
		subkey,
		value,
		RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY,
		None,
		Some(buf.as_mut_ptr().cast()),
		Some(&mut required)) }.ok().unwrap();
	
	let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
	let path = PathBuf::from(OsString::from_wide(&buf[..len])).join("bin");
	
	let mut latest: Option<(SdkVersion, OsString)> = None;
	
	for dir in fs::read_dir(&path).unwrap().filter_map(|x| x.ok()) {
		let name = dir.file_name();
		
		if let Ok(curr) = name.to_string_lossy().parse() {
			match latest {
				Some((x, _)) => if curr <= x { continue },
				None => {}
			}
			_ = latest.insert((curr, name));
		}
	}
	
	let (_, s) = latest.expect("no Sdk version is found");
	return path.join(s).join(r"x64\rc.exe");
	
	#[derive(PartialEq, PartialOrd, Clone, Copy)]
	struct SdkVersion(u16, u16, u16, u16);

	impl str::FromStr for SdkVersion {
		type Err = ();
		
		fn from_str(s: &str) -> Result<Self, Self::Err> {
			let mut items = s.splitn(4, '.');
			Ok(Self(
				items.next().ok_or(())?.parse().map_err(|_| ())?,
				items.next().ok_or(())?.parse().map_err(|_| ())?,
				items.next().ok_or(())?.parse().map_err(|_| ())?,
				items.next().ok_or(())?.parse().map_err(|_| ())?
			))
		}
	}
}
