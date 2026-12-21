import { createRoot } from "react-dom/client";
import { CodeDemo } from "./CodeDemo";
import { WayDemo } from "./WayDemo";

const DEMOS = { code: CodeDemo, way: WayDemo };

/** Play a demo inside `element` (site/chat.js). */
export function mount(element: HTMLElement, name: keyof typeof DEMOS) {
  const Demo = DEMOS[name];
  createRoot(element).render(<Demo />);
}
