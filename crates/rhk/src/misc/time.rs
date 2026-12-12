use windows::Win32::{
	Foundation::SYSTEMTIME,
	Globalization::{ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx, LOCALE_NAME_SYSTEM_DEFAULT,
		TIME_FORMAT_FLAGS},
	System::SystemInformation::GetLocalTime};
use windows_core::PCWSTR;

pub fn now_fmt(f: &str) -> String {
	let now = unsafe { GetLocalTime() };
	
	let time = [b'h' as u16, b'H' as u16, b'm' as u16, b's' as u16, b't' as u16];
	let date = [b'd' as u16, b'M' as u16, b'y' as u16, b'g' as u16];
	
	let mut pat = Vec::<u16>::new();
	let mut buf = Vec::<u16>::new();
	
	#[derive(PartialEq, Eq)]
	enum State { None, Time, Date }
	
	let mut state = State::None;
	let mut quoted = false;
	
	for x in f.encode_utf16() {
		if quoted {
			if x == b'\'' as u16 {
				quoted = false;
			}
		} else if time.contains(&x) {
			if state == State::Date {
				add_date(&mut pat, &mut buf, now);
			}
			state = State::Time;
		} else if date.contains(&x) {
			if state == State::Time {
				add_time(&mut pat, &mut buf, now);
			}
			state = State::Date;
		} else {
			if x == b'\'' as u16 {
				quoted = true;
			}
		}
		
		pat.push(x);
	}
	
	if pat.len() != 0 {
		match state {
			State::None => buf.extend_from_slice(&pat),
			State::Time => add_time(&mut pat, &mut buf, now),
			State::Date => add_date(&mut pat, &mut buf, now)
		}
	}
	
	String::from_utf16(&buf).expect("OS should give valid UTF-16")
}

fn add_time(pat: &mut Vec<u16>, buf: &mut Vec<u16>, now: SYSTEMTIME) {
	add_inner(pat, buf, now, |p, b, n| {
		unsafe { GetTimeFormatEx(
			LOCALE_NAME_SYSTEM_DEFAULT, TIME_FORMAT_FLAGS(0), Some(&n), PCWSTR(p.as_ptr()), b) }
	});
}

fn add_date(pat: &mut Vec<u16>, buf: &mut Vec<u16>, now: SYSTEMTIME) {
	add_inner(pat, buf, now, |p, b, n| {
		unsafe { GetDateFormatEx(
			LOCALE_NAME_SYSTEM_DEFAULT, ENUM_DATE_FORMATS_FLAGS(0), Some(&n), PCWSTR(p.as_ptr()), b, None) }
	});
}

fn add_inner(
	pat: &mut Vec<u16>,
	buf: &mut Vec<u16>,
	now: SYSTEMTIME,
	func: fn(&mut Vec<u16>, Option<&mut [u16]>, SYSTEMTIME) -> i32)
{
	pat.push(0);
	
	let n = func(pat, None, now);
	let mut buffer = vec![0u16; n as usize];
	
	let n = func(pat, Some(&mut buffer), now);
	buf.extend_from_slice(&buffer[..(n-1) as usize]);
	
	pat.clear();
}
