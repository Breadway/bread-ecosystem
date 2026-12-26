// Linux input-event-codes.h keycodes, as consumed by `ydotool key <code>:<0|1>`.
export const KEYCODES: Record<string, number> = {
  esc: 1, escape: 1,
  "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9, "9": 10, "0": 11,
  minus: 12, "-": 12,
  equal: 13, "=": 13,
  backspace: 14,
  tab: 15,
  q: 16, w: 17, e: 18, r: 19, t: 20, y: 21, u: 22, i: 23, o: 24, p: 25,
  leftbrace: 26, "[": 26,
  rightbrace: 27, "]": 27,
  enter: 28, return: 28,
  ctrl: 29, leftctrl: 29, control: 29,
  a: 30, s: 31, d: 32, f: 33, g: 34, h: 35, j: 36, k: 37, l: 38,
  semicolon: 39, ";": 39,
  apostrophe: 40, "'": 40,
  grave: 41, "`": 41,
  shift: 42, leftshift: 42,
  backslash: 43, "\\": 43,
  z: 44, x: 45, c: 46, v: 47, b: 48, n: 49, m: 50,
  comma: 51, ",": 51,
  dot: 52, period: 52, ".": 52,
  slash: 53, "/": 53,
  rightshift: 54,
  kpasterisk: 55,
  alt: 56, leftalt: 56,
  space: 57,
  capslock: 58,
  f1: 59, f2: 60, f3: 61, f4: 62, f5: 63, f6: 64, f7: 65, f8: 66, f9: 67, f10: 68,
  numlock: 69,
  scrolllock: 70,
  f11: 87, f12: 88,
  kpenter: 96,
  rightctrl: 97,
  kpslash: 98,
  sysrq: 99, printscreen: 99, print: 99,
  rightalt: 100,
  home: 102,
  up: 103,
  pageup: 104,
  left: 105,
  right: 106,
  end: 107,
  down: 108,
  pagedown: 109,
  insert: 110,
  delete: 111, del: 111,
  mute: 113,
  volumedown: 114,
  volumeup: 115,
  pause: 119,
  menu: 127, compose: 127,
  f13: 183, f14: 184, f15: 185, f16: 186, f17: 187, f18: 188, f19: 189, f20: 190,
  f21: 191, f22: 192, f23: 193, f24: 194,
  leftmeta: 125, meta: 125, super: 125, win: 125, cmd: 125,
  rightmeta: 126,
  brightnessdown: 224,
  brightnessup: 225,
  playpause: 164, play: 164,
  nextsong: 163, next: 163,
  previoussong: 165, prev: 165, previous: 165,
};

export function keycodeFor(name: string): number {
  const code = KEYCODES[name.toLowerCase()];
  if (code === undefined) {
    throw new Error(
      `Unknown key name "${name}". See src/keymap.ts for the supported key list.`
    );
  }
  return code;
}

// "ctrl+shift+t" -> [29, 42, 20] (press order), released in reverse
export function parseCombo(combo: string): number[] {
  return combo
    .split("+")
    .map((part) => part.trim())
    .filter(Boolean)
    .map(keycodeFor);
}
