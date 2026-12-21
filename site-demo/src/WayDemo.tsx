import type { Act } from "../kit/act";
import { Stage } from "../kit/stage";
import { Art, Bar, I, LILY, ELLIE, Pill, Session, TopBar, ZOE } from "./shared";
import { Game } from "./Game";
import "./demos.css";

/* Out of the way: the window is dragged short over a game until it's one row,
   as in the app (TINY_BELOW in src/lib/app.svelte.ts), and from then on only a
   note says what happened. Opening the row again starts over. */
const FULL = { wide: 436, compact: 344 };
const TINY = 88;
const TINY_BELOW = 170;
/** `h` is the window's height while it isn't full. */
type S = { h: number | null; held: boolean; on: boolean; note: "pause" | "play"; show: boolean };
const initial: S = { h: null, held: false, on: true, note: "pause", show: false };
const zoe = { ...ZOE, you: true };

const script = async (a: Act<S>) => {
  await a.wait(1100);
  await a.move("edge");
  const full = FULL[a.layout];
  const from = a.center("edge");
  await a.set({ h: full, held: true });
  await a.drag({ x: from.x, y: from.y - (full - TINY) }, (at, start) => a.put({ h: Math.round(full + at.y - start.y) }), { duration: 900, cursor: "preserve" });
  await a.set({ h: TINY, held: false });
  a.mark("folded");
  a.move("rest");
  await a.wait(1500);
  await a.set({ on: false, note: "pause", show: true });
  a.mark("paused");
  await a.wait(2100);
  await a.set({ show: false });
  await a.wait(500);
  await a.set({ on: true, note: "play", show: true });
  await a.wait(1900);
  await a.set({ show: false });
  await a.wait(500);
  await a.click("open");
  await a.set({ h: null });
  a.mark("opened");
  await a.move("rest");
  await a.wait(500);
};

export function WayDemo() {
  return (
    <Stage
      width={700} height={460} fill compact={{ below: 600, width: 320, height: 420 }}
      initial={initial} poster={{ h: TINY, held: false, on: false, note: "pause", show: true }} script={script}
      cursor={{ at: { wide: { x: 250, y: 300 }, compact: { x: 150, y: 330 } }, style: "arrow" }}
      theme="dark" fidelity="realistic" className="dm"
    >
      {(s, _rect, layout) => {
        const tiny = s.h !== null && s.h < TINY_BELOW;
        return <>
          <Game />
          <span className={`dm-note ${layout}`} data-show={s.show}><Pill icon={s.note}>{s.note === "pause" ? "Paused by Lily" : "Resumed by Lily"}</Pill></span>
          <div className={`attune dm-way ${layout}`} data-held={s.held} style={{ height: s.h ?? FULL[layout] }}>
            <div className="dm-full" data-off={tiny}><TopBar /><Session people={[LILY, ELLIE]} late={zoe} playing={s.on} /></div>
            <div className="dm-tiny" data-off={!tiny}>
              <Art i={0} size={64} r={10} />
              <div><b>Midnight Static</b><em>Paper Satellites</em><span>{[LILY, ELLIE, zoe].map((p) => <I key={p.name} n="check" size={14} w={2.4} />)}</span></div>
              <p><I n="pin" size={16} /><span data-target="open" data-cursor="pointer"><I n="expand" size={16} /></span></p>
              <Bar at={102} playing={s.on} />
            </div>
            <span className="dm-edge" data-target="edge" data-cursor={tiny && !s.held ? undefined : "resize-ns"} />
          </div>
          <span className="dm-rest" data-target="rest" data-layout={layout} data-way />
        </>;
      }}
    </Stage>
  );
}
