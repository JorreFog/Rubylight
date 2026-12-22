// The console's words on Linux: where upstream's text names a Windows part, the Linux host's
// console names what does that job here. Used by vite.config with RUBYLIGHT_TARGET=linux, so the
// sources stay upstream's. A text upstream has since changed stops the build: look at it again.
export const WORDS = [
  // The Linux host also encodes on the CPU, only when it is chosen here.
  ["{ value: 'pyrowave', label: 'PyroWave (auto for other codecs)' }] },\n    aliases: { spellings: { amdvce: 'amf',", "{ value: 'software', label: 'Software (CPU)' }] },\n    aliases: { spellings: { amdvce: 'amf',"],
  // framegen::DEFAULT_VIRTUAL_REFRESH
  ["no: 'disabled', off: 'disabled' } },\n    default: 'legacy',", "no: 'disabled', off: 'disabled' } },\n    default: 'enabled',"],
  ['Leave on 2× unless tuning frame pacing', 'Leave on 4× unless tuning frame pacing'],
  ['Leave blank to use the Windows name.', 'Leave blank to use the computer’s name.'],
  ["defaultText: 'Windows computer name'", "defaultText: 'Computer name'"],
  ['Leave empty to use the Windows computer name', 'Leave empty to use the computer’s name'],
  ["(requires Windows Graphics Capture).", '.'],
  [" (requires Windows Graphics Capture while rotated)", ''],
  ["hint=\"Windows text and app scaling for this device's display;", "hint=\"Text and app scaling for this device's display;"],
  ['resolution and scaling changes you make in Windows on', 'resolution and scaling changes you make on'],
  ['hint="Windows playback device', 'hint="Playback device'],
  ['hint="Windows ICC color profile', 'hint="ICC color profile'],
  ['Windows remembers the virtual display’s resolution', 'The desktop remembers the virtual display’s resolution'],
  ['Windows then remembers them', 'The desktop then remembers them'],
  ['Crops the Windows title bar', 'Crops the title bar'],
  ['touchscreen input directly to Windows', 'touchscreen input directly to the desktop'],
  ['Windows restarts it after a crash', 'systemd restarts it after a crash'],
  ['Unavailable — requires the Windows service', 'By pacman, with the rest of this PC'],
  ["Average from Windows' present to", "Average from the desktop's present to"],
  ["From Windows' present to", "From the desktop's present to"],
  ["usual path from Windows' present", "usual path from the desktop's present"],
  ["wgc: 'Windows Graphics Capture'", "wgc: 'Desktop capture'"],
  ["label: 'Windows Graphics Capture'", "label: 'Desktop capture'"],
  ["label: 'Desktop Duplication'", "label: 'Direct screen readout (KMS)'"],
  ['with Windows capture as fallback', 'with the desktop’s own capture as fallback'],
  ["Windows didn't list this PC's displays.", "The desktop didn't list this PC's displays."],
  ['Windows Firewall blocks Rubylight', 'The firewall blocks Rubylight'],
  ['settings that Windows cannot read', 'settings that Linux cannot read'],
  ['Lock Windows 10 seconds after', 'Lock the PC 10 seconds after'],
  ['You can unlock Windows from', 'You can unlock the PC from'],
  ['Forwarded devices appear in Windows as', 'Forwarded devices appear on the PC as'],
  ['Runs as the signed-in Windows user.', 'Runs as the signed-in user.'],
  ['under the signed-in Windows user', 'under the signed-in user'],
  ['placed on the Windows clipboard as both bitmap and PNG', 'placed on the clipboard as PNG'],
  ['via Windows qWAVE (DSCP', 'by marking packets (DSCP'],
  ['icon in the Windows system tray', 'icon in the system tray'],
  ['Automatic installation requires the Windows service and runs after one minute with no active streams or launched apps.', 'Your package manager installs updates.'],
  ['if the Windows default playback device', 'if the default playback device'],
  ['if Windows or another app changes', 'if the desktop or another app changes'],
  ['Sets Steam Streaming Microphone as the Windows default input', 'Sets Rubylight’s virtual microphone as the default input'],
  ['must select Default or Steam Streaming Microphone', 'must select Default or Rubylight’s virtual microphone'],
  ['Right Alt as Windows key', 'Right Alt as Super key'],
  ['right Alt key to the Windows key', 'right Alt key to the Super key'],
  ['Injection uses standard Windows software input.', 'Injection uses the desktop’s own software input.'],
  ["label: 'Windows injection'", "label: 'Desktop injection'"],
  ['as a Windows precision touchpad', 'as a precision touchpad'],
  ["description: 'Windows playback device to capture", "description: 'Playback device to capture"],
  ['set as the Windows default during', 'set as the default during'],
  ['without making it the Windows default', 'without making it the default'],
  ['on Windows build 20348 or newer', 'of the app’s PipeWire streams'],
  ["Windows HDR Calibration profile", 'HDR color profile'],
  ["label: 'Windows HDR mode'", "label: 'Desktop HDR mode'"],
  ['automatically toggles Windows HDR on', 'automatically turns the desktop’s HDR on'],
  ['one virtual display per device on Windows 11 23H2+ and uses a physical monitor on older Windows', 'one virtual display per device with the rubylight-vdisplay driver installed and uses a physical monitor without it'],
  ['remove a remote monitor from Windows:', 'remove a remote monitor from the desktop:'],
  ['One for each device on Windows 11 23H2 or later, otherwise a monitor', 'One for each device with the driver installed, otherwise a monitor'],
  ['description: "Windows text and app scaling', 'description: "Text and app scaling'],
  ["Keep uses Windows' remembered scale", "Keep uses the desktop's remembered scale"],
  ['Choosing a scale Windows does not support', 'Choosing a scale the desktop does not support'],
  ['touch input directly to Windows, or', 'touch input directly to the desktop, or'],
  ['full input allows operating Windows', 'full input allows operating the PC'],
  ['because this Windows version cannot run Rubylight’s virtual display driver (requires Windows 11 23H2 or later)', 'because Rubylight’s virtual display driver is not loaded (install rubylight-vdisplay-dkms)'],
  ['Needs Windows 11 23H2 or later', 'Needs the rubylight-vdisplay driver'],
  ['by their Windows device ID', 'by their PCI address'],
  ['Windows device ID to pick between', 'PCI address to pick between'],
  ['captures frames from Windows.', 'captures frames from the desktop.'],
  ['Windows Graphics Capture on physical displays', 'the desktop’s own capture on physical displays'],
  ['reserved by Windows Remote Desktop (RDP)', 'reserved by Remote Desktop (RDP)'],
  ['from your signed-in Windows account', 'from your signed-in account'],
  ['to your signed-in Windows account', 'to your signed-in account'],
  ['files from your Windows account', 'files from your account'],
  ['files under your Windows account', 'files under your account'],
  ['under your signed-in Windows account', 'under your signed-in account'],
  ['Work uses your signed-in Windows account', 'Work uses your signed-in account'],
  ['Drawn as Windows arranges the displays. To move one, use Windows’ display settings.', 'Drawn as the desktop arranges the displays. To move one, use its display settings.', 'optional'],
];
export default function linuxWords() {
  const seen = new Set();
  return {
    name: 'rubylight-linux-words', enforce: 'pre', apply: 'build',
    transform(code, id) {
      if (!/\/src\/.*\.(svelte|ts)$/.test(id)) return null;
      let out = code;
      for (const [from, to] of WORDS) if (out.includes(from)) { seen.add(from); out = out.replaceAll(from, to); }
      return out === code ? null : { code: out, map: null };
    },
    buildEnd(error) {
      const gone = WORDS.filter(([from, , rule]) => rule !== 'optional' && !seen.has(from)).map(([from]) => from);
      if (!error && gone.length) this.error('linux-words.mjs: upstream no longer says:\n  ' + gone.join('\n  '));
    },
  };
}
