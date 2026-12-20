// How sync states are shown: always an icon and text, never colour alone.

import type { Participant, SyncState } from "./api";
import type { Pose } from "./cat";
import type { IconName } from "./Icon.svelte";

// "busy" has a colour of its own: with the Match theme the accent can be
// the same green or red as another state.
export type BadgeTone = "success" | "warning" | "danger" | "muted" | "busy";

export interface Badge {
  text: string;
  icon: IconName;
  tone: BadgeTone;
  busy?: boolean;
}

/** Whether this client's own badge is worth showing (being in sync shows
 *  next to "you" in the listeners). */
export function showsOwnBadge(status: { sync: SyncState; behindMs: number | null }): boolean {
  return status.sync !== "synced" || status.behindMs !== null;
}

export function ownBadge(sync: SyncState, behindMs: number | null = null): Badge {
  switch (sync) {
    case "synced":
      if (behindMs !== null) {
        const seconds = Math.max(1, Math.round(Math.abs(behindMs) / 1000));
        const text = `${seconds} s ${behindMs < 0 ? "ahead" : "behind"}`;
        return { text, icon: "refresh", tone: "warning", busy: true };
      }
      return { text: "In sync", icon: "check", tone: "success" };
    case "resyncing":
      return { text: "Catching up", icon: "refresh", tone: "busy", busy: true };
    case "waitingForNextSong":
      return { text: "Waiting for the next song", icon: "clock", tone: "warning" };
    case "steppedOut":
      return { text: "Stepped out", icon: "eject", tone: "muted" };
    case "error":
      return { text: "Out of sync", icon: "alert", tone: "danger" };
    case "reconnecting":
      return { text: "Reconnecting", icon: "cloudOff", tone: "warning", busy: true };
    case "ended":
      return { text: "Ended", icon: "x", tone: "muted" };
  }
}

/** Why you're not following and what happens next, or null. */
export function ownHint(sync: SyncState, interruption: string | null, provider: string): string | null {
  switch (sync) {
    case "waitingForNextSong":
      return `This song isn't on ${provider}.`;
    case "steppedOut":
      if (interruption === "preview") return `${provider} only plays previews without a subscription.`;
      if (interruption) return `An ad is playing on ${provider}. You'll rejoin when it's over.`;
      return null;
    case "error":
      return `${provider} lost step with the session. Resync to catch up.`;
    default:
      return null;
  }
}

/** The cat's face in the header: asleep outside a session, else how the
 *  session is going for you. */
export function catPose(sync: SyncState | null): Pose {
  switch (sync) {
    case null:
    case "ended":
      return "asleep";
    case "synced":
      return "happy";
    case "resyncing":
    case "reconnecting":
      return "hurry";
    case "waitingForNextSong":
    case "steppedOut":
      return "relaxed";
    case "error":
      return "worried";
  }
}

export function participantBadge(participant: Participant): Badge {
  if (!participant.connected) return { text: "Reconnecting", icon: "cloudOff", tone: "warning" };
  switch (participant.status) {
    case "synced":
      return { text: "In sync", icon: "check", tone: "success" };
    case "resyncing":
      return { text: "Catching up", icon: "refresh", tone: "busy" };
    case "waitingForNextSong":
      return { text: "Waiting for next song", icon: "clock", tone: "warning" };
    case "detached":
      return { text: "Stepped out", icon: "eject", tone: "muted" };
    case "error":
      return { text: "Out of sync", icon: "alert", tone: "danger" };
  }
}

export function formatTime(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}
