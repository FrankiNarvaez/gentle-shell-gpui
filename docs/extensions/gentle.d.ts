// Experimental TypeScript declarations for the `gentle` global a user
// extension's main.js sees, contract `"api": 0` (docs/extensions.md).
//
// EXPERIMENTAL: these types match `"api": 0` as the app implements it today
// and may change without notice, including within `api: 0`. The app never
// reads this file; it only helps your editor and `tsc` check your main.js.
//
// Use it from plain JavaScript (main.js stays a script: no import/export):
//
//   // @ts-check
//   /// <reference path="gentle.d.ts" />
//
// at the top of main.js, with a copy of this file next to it (adjust the
// path), or a jsconfig.json / tsconfig.json beside main.js:
//
//   { "compilerOptions": { "allowJs": true, "checkJs": true, "noEmit": true,
//                          "lib": ["es2020"] },
//     "files": ["main.js", "gentle.d.ts"] }
//
// Check one file from the command line:
//
//   npx -y -p typescript@5 tsc --noEmit --allowJs --checkJs --lib es2020 main.js gentle.d.ts
//
// There is no DOM, no Node and no `setTimeout`, `fetch`, `require` or
// `import`: only the ECMAScript built-ins (`--lib es2020`) and `gentle`.

declare namespace GentleApi {
  /** A timer's id, as `every` and `after` return it. */
  type TimerId = number;

  /** A declared setting's value: `toggle` → boolean, `choice` → one of its
   *  `choices` (number or string), `text` → string, `number` → number. */
  type SettingValue = boolean | number | string;

  /** The declared settings' current values by setting id, read-only (the
   *  object is frozen). A stored value that no longer fits its declaration
   *  arrives as its default. */
  interface Settings {
    readonly [id: string]: SettingValue;
  }

  /** One button of a notice. */
  interface NoticeAction {
    /** The id rule: 1–64 characters of a-z, 0-9 and -, starts with a letter,
     *  no `--`, not a Windows device name. Unique within the notice. */
    id: string;
    /** Required, not blank; cut at 40 characters with `…`. */
    label: string;
  }

  /**
   * The argument of `gentle.notify`. A notice whose JSON is over 64 KiB is
   * rejected whole. A missing or bad id or title, a blank title or action
   * label, more than 3 actions, two actions with one id, an unknown
   * `placement`, a `timeoutMs` that isn't a positive whole number or a
   * wrong type rejects the notice, with every problem in one line of the
   * extension's log (`notify` doesn't throw).
   */
  interface Notice {
    /** Required; the id rule. The same id replaces your earlier notice. */
    id: string;
    /** Required, not blank; cut at 120 characters with `…`. */
    title: string;
    /** Optional; cut at 1,000 characters with `…`. */
    body?: string;
    /** At most 3; more rejects the notice. */
    actions?: NoticeAction[];
    /** `"corner"` (default; at most three visible) or `"center"` (one
     *  visible at a time; takes the keyboard, Escape closes it). */
    placement?: 'corner' | 'center';
    /** Closes by itself this long after it shows (sending `dismissed`). A
     *  positive whole number of milliseconds; a longer one becomes
     *  2³¹−1 ms (about 24.8 days). */
    timeoutMs?: number;
  }

  /** Each event's payload. */
  interface Events {
    /** The person ran one of your palette commands (`commands[].id`). */
    command: { id: string };
    /** The person chose an action of your notice (both are ids). */
    action: { notice: string; action: string };
    /** The person closed your notice without choosing an action, or its
     *  `timeoutMs` ran out. */
    dismissed: { notice: string };
    /** A setting changed in Configuration; `values` has every setting (the
     *  same object `gentle.settings` now returns). */
    settings: { values: Settings };
    /** The interface language changed (`"en"`, `"es"`…). */
    language: { language: string };
  }

  type EventName = keyof Events;

  /**
   * Private JSON storage, kept in memory on the extension's thread (`get`
   * never waits on the disk) and saved at most once a second.
   *
   * Limits: the whole storage 1 MiB serialized, one value 64 KiB serialized,
   * keys of 1–128 characters, 32 levels of nested arrays and objects.
   * A key that isn't a string throws a `TypeError`.
   */
  interface Storage {
    /** The stored JSON value (a fresh copy), or `undefined` when the key
     *  has none. */
    get<T = any>(key: string): T | undefined;
    /** Stores `value` as `JSON.stringify` makes it. Throws a `RangeError`
     *  when a limit would be exceeded, and a `TypeError` when the value has
     *  no JSON (`undefined`, a function). */
    set(key: string, value: unknown): void;
    /** Removes a key; nothing happens when it has none. */
    remove(key: string): void;
  }

  /**
   * A color: `'#rgb'`, `'#rrggbb'`, `'#rrggbbaa'`, `'rgb(…)'`, `'rgba(…)'`
   * or a number `0xRRGGBB`; anything else is white.
   */
  type Color = string | number;

  /** A path built once and drawn many times (`g.path()`). Every method
   *  returns the path, so calls chain. */
  interface Path {
    moveTo(x: number, y: number): Path;
    lineTo(x: number, y: number): Path;
    quadTo(cx: number, cy: number, x: number, y: number): Path;
    curveTo(c1x: number, c1y: number, c2x: number, c2y: number, x: number, y: number): Path;
    /** An arc around (cx, cy) from angle `from` to `to` (radians), joined to
     *  the current point. */
    arc(cx: number, cy: number, r: number, from: number, to: number): Path;
    ellipse(cx: number, cy: number, rx: number, ry: number): Path;
    rect(x: number, y: number, w: number, h: number): Path;
    close(): Path;
    fill(color: Color, alpha?: number): Path;
    stroke(color: Color, alpha?: number, width?: number): Path;
    /** A linear gradient over the path's bounds; `angle` in degrees,
     *  180 = top to bottom. */
    fillGradient(angle: number, from: Color, to: Color, alpha?: number): Path;
  }

  /**
   * What a canvas frame draws with (the theme scenes' kit). `alpha` goes
   * from 0 to 1 and defaults to 1.
   *
   * Per frame at most 12,000 shapes, 4,000 glows in at most 32 different
   * color and alpha levels, 4,000 text characters in at most 128 different
   * character, size and weight combinations, 128 lines, polylines and paths,
   * and 8,192 path points; every number finite and within ±10¹². A frame
   * past any of these is not drawn and the log says which limit it broke.
   */
  interface Graphics {
    /** The overlay's width in pixels. */
    readonly width: number;
    /** The overlay's height in pixels. */
    readonly height: number;
    /** `false` for a still frame (window not focused, or motion reduced):
     *  draw a resting pose. */
    readonly moving: boolean;
    /** A filled rectangle, rounded by `radius` (default 0). */
    rect(x: number, y: number, w: number, h: number, color: Color, alpha?: number, radius?: number): void;
    /** A filled circle centered on (x, y). */
    circle(x: number, y: number, r: number, color: Color, alpha?: number): void;
    /** A filled ellipse. */
    ellipse(x: number, y: number, rx: number, ry: number, color: Color, alpha?: number): void;
    /** A line, `width` 1 by default. */
    line(x1: number, y1: number, x2: number, y2: number, color: Color, alpha?: number, width?: number): void;
    /** A filled polygon through [x0, y0, x1, y1, …] (3 points or more). */
    poly(points: ArrayLike<number>, color: Color, alpha?: number): void;
    /** An open stroke through [x0, y0, …] (2 points or more), `width` 1 by
     *  default. */
    polyline(points: ArrayLike<number>, color: Color, alpha?: number, width?: number): void;
    /** Monospace text centered on (x, y); `size` 13 and not bold by
     *  default. */
    text(x: number, y: number, text: unknown, color: Color, alpha?: number, size?: number, bold?: boolean): void;
    /** A soft radial glow fading out at `r`. */
    glow(x: number, y: number, r: number, color: Color, alpha?: number): void;
    /** A rectangle with a linear gradient; `angle` in degrees, 180 = top to
     *  bottom. Follows translate and scale, not rotation. */
    gradient(x: number, y: number, w: number, h: number, angle: number, from: Color, to: Color, alpha?: number): void;
    /** A new, empty path. */
    path(): Path;
    /** Saves the transform; `restore` brings it back. */
    save(): void;
    restore(): void;
    resetTransform(): void;
    translate(x: number, y: number): void;
    /** `sy` defaults to `sx`. */
    scale(sx: number, sy?: number): void;
    rotate(radians: number): void;
  }

  interface Canvas {
    /**
     * Sets the function that draws each frame of the overlay (one function;
     * a later call replaces it). `t` is seconds since the overlay started.
     * A frame has a 16 ms CPU budget. Throws a `TypeError` when `fn` isn't
     * a function.
     */
    draw(fn: (g: Graphics, t: number) => void): void;
  }

  interface Overlay {
    /**
     * Shows the canvas over the active window for `ms` milliseconds, rounded
     * up to whole milliseconds, at most 2³¹−1. `0` or less plays nothing; a
     * value that isn't a number (or `NaN`) logs an error. One overlay plays
     * at a time: another extension's waits its turn, and its `ms` and `t`
     * start when it shows.
     */
    play(ms: number): void;
  }

  interface Gentle {
    /**
     * Calls `fn` every `ms` milliseconds; returns its id. Ticks missed while
     * the extension was busy are not replayed. A delay under 10 ms (negative
     * and `NaN` too) becomes 10 ms; one over 2³¹−1 ms (about 24.8 days)
     * becomes that. At most 64 timers live at once: one more throws a
     * `RangeError`. Throws a `TypeError` when `ms` isn't a number or `fn`
     * isn't a function. One callback has a 50 ms CPU budget.
     */
    every(ms: number, fn: () => void): TimerId;
    /** Calls `fn` once after `ms` milliseconds; returns its id. The same
     *  clamps, limit and errors as `every`. */
    after(ms: number, fn: () => void): TimerId;
    /** Stops a timer; an id that isn't live is ignored. */
    cancel(id: TimerId): void;
    /**
     * Adds a handler for `event` (handlers run in the order added; there is
     * no way to remove one). Throws a `TypeError` for an unknown event or a
     * handler that isn't a function. One handler call has a 50 ms CPU
     * budget.
     */
    on<K extends EventName>(event: K, fn: (payload: Events[K]) => void): void;
    /**
     * Shows a notice. Problems are not thrown: they go to the extension's
     * log. One call (a timer callback, a handler, main.js) may queue at most
     * 256 notices, logs and other effects, and 256 KiB of their text; the
     * rest is dropped with a line in the log.
     */
    notify(notice: Notice): void;
    /** Closes your notice with that id, visible or waiting (no `dismissed`
     *  is sent). An id that isn't a notice id logs an error. */
    closeNotice(id: string): void;
    /** A line in the extension's log (strings as they are, anything else as
     *  JSON), cut at 500 characters. The log keeps the last 200 lines. */
    log(...values: unknown[]): void;
    /** Milliseconds since the app started. */
    uptime(): number;
    /** The declared settings' current values, read-only. */
    readonly settings: Settings;
    /** The interface language's code (`"en"`, `"es"`). */
    readonly language: string;
    readonly storage: Storage;
    readonly canvas: Canvas;
    readonly overlay: Overlay;
  }
}

/** The extension's only global besides the ECMAScript built-ins. Frozen. */
declare const gentle: GentleApi.Gentle;
