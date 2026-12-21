import { useId, useMemo, type CSSProperties, type ReactNode } from "react";
import { catMarkup, viewBox, type Pose } from "../../src/lib/cat";
import tidal from "../../src/assets/tidal.svg?raw";
import spotify from "../../src/assets/spotify.svg?raw";
import ytm from "../../src/assets/youtube-music.svg?raw";
import apple from "../../src/assets/apple-music.svg?raw";
import "./cat.css";

export type { Pose };
export function Cat({ pose = "rest", size, live = true, className = "", style }: { pose?: Pose; size?: number | string; live?: boolean; className?: string; style?: CSSProperties }) {
  const id = "c" + useId().replace(/:/g, "");
  const html = useMemo(() => catMarkup(pose, id), [pose, id]);
  return (
    <svg className={`kitty ${live ? "live" : ""} ${className}`} data-pose={pose} viewBox={viewBox(0)} style={{ width: size, height: size, ...style }} aria-hidden="true">
      <g className="hopper"><g className="face"><g className="pose" key={pose} dangerouslySetInnerHTML={{ __html: html }} /></g></g>
    </svg>
  );
}

export type Service = "tidal" | "spotify" | "ytm" | "apple";
const LOGO: Record<Service, string> = { tidal, spotify, ytm, apple };
const url = (svg: string) => `url("data:image/svg+xml,${encodeURIComponent(svg)}")`;
export function Logo({ of, size = 18, style }: { of: Service; size?: number | string; style?: CSSProperties }) {
  const mask = `${url(LOGO[of])} center / contain no-repeat`;
  return <span aria-hidden="true" style={{ flex: "none", display: "inline-block", width: size, height: size, background: "currentColor", WebkitMask: mask, mask, ...style }} />;
}

const P: Record<string, string[]> = {
  copy: ["M9 9h10v10H9z", "M5 15V5h10"], check: ["M5 12.5l4.5 4.5L19 7.5"], eject: ["M12 5l7 9H5z", "M5 19h14"],
  refresh: ["M20 11a8 8 0 0 0-14.6-4.4L4 8", "M4 4v4h4", "M4 13a8 8 0 0 0 14.6 4.4L20 16", "M20 20v-4h-4"],
  logout: ["M14 4h5v16h-5", "M10 8l-4 4 4 4", "M6 12h9"], pin: ["M9 4h6l-1 6 3 3H7l3-3z", "M12 13v7"], minimize: ["M6 12h12"], expand: ["M15 4h5v5", "M9 20H4v-5", "M20 4l-6 6", "M4 20l6-6"],
  pause: ["M8.5 5.5v13", "M15.5 5.5v13"], play: ["M8 5.5v13l10.5-6.5z"], skip: ["M6 5.5v13l9-6.5z", "M18 5v14"], prev: ["M18 5.5v13l-9-6.5z", "M6 5v14"],
  seek: ["M4 6.5v11l7.5-5.5z", "M12.5 6.5v11l7.5-5.5z"], repeat: ["M17 3l3 3-3 3", "M4 11V9a3 3 0 0 1 3-3h13", "M7 21l-3-3 3-3", "M20 13v2a3 3 0 0 1-3 3H4"],
  autoplay: ["M12 12c-2-2.5-3.5-4-5.5-4a4 4 0 0 0 0 8c2 0 3.5-1.5 5.5-4s3.5-4 5.5-4a4 4 0 0 1 0 8c-2 0-3.5-1.5-5.5-4z"],
  userPlus: ["M10 4.5a3.5 3.5 0 1 0 0 7a3.5 3.5 0 0 0 0-7", "M3.5 19.5a6.5 6.5 0 0 1 13 0", "M19 8v6", "M16 11h6"], x: ["M6 6l12 12", "M18 6L6 18"],
  down: ["M12 4v11", "M7 11l5 5 5-5", "M5 20h14"], square: ["M7 7h10v10H7z"],
};
export function I({ n, size = 16, fill, w = 1.8 }: { n: string; size?: number; fill?: boolean; w?: number }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" fill={fill ? "currentColor" : "none"} stroke="currentColor" strokeWidth={w} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" style={{ flex: "none", display: "block" }}>{P[n].map((d) => <path key={d} d={d} />)}</svg>;
}

/* Invented songs, with drawn covers. */
export const SONGS = [
  { title: "Midnight Static", artist: "Paper Satellites", len: 238 },
  { title: "Glasshouse Weather", artist: "Paper Satellites", len: 201 },
  { title: "Low Orbit", artist: "Hana Vale", len: 245 },
  { title: "Soft Machinery", artist: "The Quiet Hours", len: 178 },
  { title: "Window Seat", artist: "The Quiet Hours", len: 185 },
];
const ART: ReactNode[] = [
  <><rect width="100" height="100" fill="#ff9a62" /><circle cx="50" cy="56" r="27" fill="#ffe3b8" /><path d="M0 62h100v38H0z" fill="#4a1d63" /><g fill="#ffe3b8"><path d="M24 66h52v3H24zM29 73h42v3H29zM36 80h28v3H36zM43 87h14v3H43z" /></g><g fill="#4a1d63"><circle cx="14" cy="16" r="2" /><circle cx="82" cy="12" r="1.5" /><circle cx="70" cy="24" r="2.2" /><circle cx="32" cy="9" r="1.4" /></g></>,
  <><rect width="100" height="100" fill="#0e5c5a" /><path d="M10 100V42Q50-8 90 42v58z" fill="#8fe0cf" /><path d="M50 18v82M30 26v74M70 26v74M10 56h80M10 78h80" stroke="#0e5c5a" strokeWidth="3" /><path d="M32 100c0-26 14-32 16-44 6 14-2 22 6 26 2-8 8-12 14-14-2 18-10 18-10 32z" fill="#f26b5e" /></>,
  <><rect width="100" height="100" fill="#f7cd4d" /><circle cx="44" cy="60" r="26" fill="#d9481f" /><path d="M20 50q22 10 48 0M19 64q24 10 50 0" stroke="#a8300f" strokeWidth="4" fill="none" /><ellipse cx="44" cy="60" rx="41" ry="12" fill="none" stroke="#3b1c0c" strokeWidth="3.5" transform="rotate(-24 44 60)" /><circle cx="83" cy="41" r="6" fill="#3b1c0c" /></>,
  <><rect width="100" height="100" fill="#f5a9b8" /><g fill="#8a1f45"><circle cx="34" cy="38" r="22" /><circle cx="70" cy="68" r="18" /></g><g fill="#f5a9b8"><circle cx="34" cy="38" r="8" /><circle cx="70" cy="68" r="6" /></g><path d="M34 16h38v34M12 38v44h58" stroke="#8a1f45" strokeWidth="4" fill="none" /></>,
  <><rect width="100" height="100" fill="#2b3f8a" /><rect x="18" y="14" width="64" height="72" rx="26" fill="#a9cdf7" /><path d="M18 62q20-14 34-4t30-6v8q0 26-26 26H44q-26 0-26-24z" fill="#5f8a4e" /><circle cx="62" cy="34" r="8" fill="#fff3c9" /></>,
];
export function Art({ i, size = "100%", r = 8, className, style }: { i: number; size?: number | string; r?: number; className?: string; style?: CSSProperties }) {
  return <svg className={className} viewBox="0 0 100 100" style={{ display: "block", flex: "none", width: size, height: size, borderRadius: r, ...style }} aria-hidden="true">{ART[i % ART.length]}</svg>;
}
/** The song's covers stacked, so a change crossfades instead of cutting. */
export function Arts({ i, size = "100%", r = 8 }: { i: number; size?: number | string; r?: number }) {
  return <span style={{ position: "relative", display: "block", flex: "none", width: size, height: size, borderRadius: r, overflow: "hidden" }}>{[0, 1, 2].map((k) => <Art key={k} i={k} r={0} style={{ position: "absolute", inset: 0, opacity: k === i ? 1 : 0, transform: k === i ? "none" : "scale(1.06)", transition: "opacity .45s, transform .6s cubic-bezier(.2,.8,.2,1)" }} />)}</span>;
}
export function Bar({ song = 0, at = 102, playing = true, className = "" }: { song?: number; at?: number; playing?: boolean; className?: string }) {
  const len = SONGS[song].len;
  return <span className={`pbar ${className}`}><i key={`${song}-${at}`} style={{ transform: `scaleX(${at / len})`, animationDuration: `${len}s`, animationDelay: `-${at}s`, animationPlayState: playing ? "running" : "paused" }} /></span>;
}

/* Attune's own window, after the real app (src/screens). */
const TINT: Record<Service, [string, string]> = { tidal: ["#fff", "#000"], spotify: ["#1ed760", "#000"], ytm: ["#ff5b62", "#fff"], apple: ["#fa5a74", "#fff"] };
export function Badge({ of, size = 22 }: { of: Service; size?: number }) {
  return <span style={{ flex: "none", display: "grid", placeItems: "center", width: size, height: size, borderRadius: "50%", background: TINT[of][0], color: TINT[of][1] }}><Logo of={of} size={size * 0.62} /></span>;
}
export type Person = { name: string; of: Service; you?: boolean; host?: boolean; busy?: boolean };
export const LILY: Person = { name: "Lily", of: "tidal", host: true };
export const ELLIE: Person = { name: "Ellie", of: "spotify" };
export const ZOE: Person = { name: "Zoe", of: "ytm" };
export function Chip({ p }: { p: Person }) {
  return <span className={`a-chip ${p.busy ? "busy" : ""}`}><Badge of={p.of} /><b>{p.name}</b>{(p.you || p.host) && <em>{[p.you && "you", p.host && "host"].filter(Boolean).join(" · ")}</em>}<span className="st"><I n={p.busy ? "refresh" : "check"} size={14} w={2.2} />{p.busy && "Catching up"}</span></span>;
}
/** `inside`: in a session. The code and Leave stay mounted, so they fade. */
export function TopBar({ pose = "happy", inside = true, leave }: { pose?: Pose; inside?: boolean; leave?: boolean }) {
  return (
    <div className="a-top">
      <Cat pose={pose} size={26} />
      <span className="a-code" data-off={!inside}>KWPZ<I n="copy" size={14} /></span>
      <span style={{ flex: 1 }} />
      {leave && <span className="a-leave" data-off={!inside} data-target="leave" data-cursor="pointer"><I n="logout" size={14} />Leave</span>}
      <span className="a-cap">
        <I n="pin" size={16} />
        <I n="minimize" size={16} />
      </span>
    </div>
  );
}
/** `late` is the listener on the second row, who opens its room on arriving. */
export function Session({ people, late, here = true, song = 0, queue = [1, 2, 3, 4], at = 102, playing = true }: { people: Person[]; late: Person; here?: boolean; song?: number; queue?: number[]; at?: number; playing?: boolean }) {
  const s = SONGS[song];
  return <div className="a-session">
    <div className="a-now"><Arts i={song} size={96} r={13} /><div><b className="a-title">{s.title}</b><span className="a-artist">{s.artist}</span><Bar song={song} at={at} playing={playing} /></div></div>
    <div className="a-row"><span className="a-btn"><I n="eject" size={16} />Step out</span><I n="repeat" size={18} /><I n="autoplay" size={18} /></div>
    <p className="a-h">Listening <small>{people.length + (here ? 1 : 0)}</small></p>
    <div className="a-people">{people.map((p) => <Chip key={p.name} p={p} />)}</div>
    <div className="a-late" data-here={here}><div><Chip p={late} /></div></div>
    <p className="a-h">Playing Next <small>{queue.length}</small></p>
    <div className="a-queue">{queue.map((q, i) => <div key={q}><Art i={q} size={40} r={8} /><span>{i ? <><u style={{ width: 120 - i * 14 }} /><u style={{ width: 76 }} /></> : <><b>{SONGS[q].title}</b><em>{SONGS[q].artist}</em></>}</span></div>)}</div>
  </div>;
}
export function Pill({ icon, children, tone = "", art }: { icon?: string; children: ReactNode; tone?: string; art?: number }) {
  return <span className={`a-pill ${tone}`}>{art !== undefined ? <Art i={art} size={20} r={10} /> : icon && <I n={icon} size={14} w={2.2} />}<span>{children}</span></span>;
}

