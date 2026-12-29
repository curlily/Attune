/*
 * Run in Deezer's page just before the reload Attune attaches with. Deezer
 * keeps its queue only in the page: after a reload it shows a default list
 * (seen live). Leave it for the adapter, which puts it back (`restoreQueue`).
 */
(async () => {
    const player = window.dzPlayer;
    const list = player?.getTrackList?.(true) ?? [];
    if (!list.length || ["ads", "triton_ads", "jingle"].includes(player.getPlayerType())) return false;
    const index = Math.max(0, player.getTrackListIndex());
    const saved = {
        at: Date.now(),
        type: player.getPlayerType(),
        listType: player.getTrackListType?.() ?? null,
        isPlaying: Boolean(player.isPlaying()),
        positionMs: Math.round((Number(player.getPosition()) || 0) * 1_000),
        repeat: Number(player.repeat) || 0,
        shuffle: Boolean(player.shuffle),
        muted: Boolean(player.isMuted?.()),
    };
    // A page can store about 5 MB: a very long queue keeps what comes next.
    for (const [from, to] of [[0, list.length], [index, index + 500], [index, index + 50]]) {
        try {
            sessionStorage.setItem("__ATTUNE_DZ_QUEUE__", JSON.stringify({
                ...saved,
                index: index - from,
                items: list.slice(from, to).map(({ data, context }) => ({ data, context })),
            }));
            break;
        } catch {
            sessionStorage.removeItem("__ATTUNE_DZ_QUEUE__");
        }
    }
    // While it plays, Deezer asks before its page is left.
    if (saved.isPlaying) {
        player.control.pause();
        await new Promise(resolve => setTimeout(resolve, 60));
    }
    return true;
})()
