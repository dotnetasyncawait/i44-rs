# i44-rs

## TODO
- [ ] audio
	- [ ] decode PCM data from .mp3 file using Media Foundation (to be able to play .mp3 files using XAudio2)
		- [ ] https://learn.microsoft.com/en-us/windows/win32/medfound/tutorial--decoding-audio
	- [x] record microphone (capture device)
	- [x] record speakers (render device)
	- [ ] play sound into a render device without using XAudio2
		- [ ] https://learn.microsoft.com/en-us/windows/win32/coreaudio/rendering-a-stream
	- [ ] make better names for recorded files
	- [ ] play sound directly into a capture device (like Soundpad does) without v-cable
- [ ] ui
	- [ ] command runner
	- [ ] mode display
	- [ ] error messages
- [ ] remove terminal once ui error-messages are implemented
- [ ] produce better errors for make_input!() macro
- [ ] hotstrs
	- [ ] :@ hotstr (menu)
- [ ] tests
	- [ ] make_input! macro
- [ ] define app context menu in .rc (https://learn.microsoft.com/en-us/windows/win32/menurc/menu-resource)
- [ ] implement
	- [ ] clipboard::wait()
	- [ ] signing executable (UIA)



Ебнешься из-за того, сколько всего тут написано))
