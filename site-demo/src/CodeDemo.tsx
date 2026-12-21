import type { Act } from "../kit/act";
import { Stage } from "../kit/stage";
import { Badge, LILY, ELLIE, Session, TopBar, ZOE } from "./shared";
import "./demos.css";

/* Joining: Lily's session on the left, Zoe typing its code on the right. The
   fourth letter joins, and Zoe turns up in both windows. */
type S = { code: string; joining: boolean; joined: boolean };
const initial: S = { code: "", joining: false, joined: false };
const lily = { ...LILY, you: true };
const zoe = { ...ZOE, you: true };

const script = async (a: Act<S>) => {
  await a.wait(700);
  await a.click("code");
  await a.wait(200);
  await a.type("code", "KWPZ", { interval: 190 });
  a.mark("typed");
  await a.set({ joining: true });
  a.move("rest");
  await a.wait(800);
  await a.set({ joined: true });
  a.mark("joined");
  await a.wait(4200);
  await a.click("leave");
  await a.set({ joined: false, joining: false, code: "" });
  a.mark("left");
  await a.move("rest");
  await a.wait(700);
};

export function CodeDemo() {
  return (
    <Stage
      width={700} height={460} fill compact={{ below: 600, width: 320, height: 400 }}
      initial={initial} poster={{ code: "KWPZ", joining: true, joined: true }} script={script}
      cursor={{ at: { wide: { x: 560, y: 390 }, compact: { x: 230, y: 350 } }, style: "arrow" }}
      theme="dark" fidelity="realistic" className="dm"
    >
      {(s, _rect, layout) => (
        <>
          {layout === "wide" && (
            <div className="attune dm-win lily">
              <TopBar />
              <Session people={[lily, ELLIE]} late={ZOE} here={s.joined} />
            </div>
          )}
          <div className={`attune dm-win zoe ${layout}`}>
            <TopBar pose={s.joined ? "happy" : s.joining ? "hurry" : "asleep"} inside={s.joined} leave />
            <div className="dm-body">
              <div className="dm-home" data-off={s.joined}>
                <b className="dm-h">Listen together</b>
                <div className="dm-card" data-target="code" data-cursor={s.joining ? undefined : "ibeam"}>
                  <b>{s.joining ? "Joining" : "Join with a code"}</b>
                  <span className="dm-code">
                    {[0, 1, 2, 3].map((i) => <i key={i} data-on={s.code.length === i && !s.joining}>{s.code[i] && <u data-typing>{s.code[i]}</u>}</i>)}
                  </span>
                </div>
                <div className="dm-card start">
                  <b>Start a session</b>
                  <span className="dm-from"><Badge of="ytm" size={36} />From YouTube Music</span>
                  <span className="dm-btn">Create</span>
                </div>
              </div>
              <div className="dm-sess" data-off={!s.joined}><Session people={[LILY, ELLIE]} late={zoe} /></div>
            </div>
          </div>
          <span className="dm-rest" data-target="rest" data-layout={layout} />
        </>
      )}
    </Stage>
  );
}
