// Keep independent providers. Browsers may gather the supplied URLs in parallel.
const STUN_SERVERS = [
  { provider: "bilibili", url: "stun:stun.chat.bilibili.com:3478" },
  { provider: "cloudflare", url: "stun:stun.cloudflare.com:3478" },
  { provider: "metered", url: "stun:stun.relay.metered.ca:80" },
  { provider: "douyu", url: "stun:stun.douyucdn.cn:18000" },
  { provider: "sipgate", url: "stun:stun.sipgate.net:10000" },
  { provider: "openuu", url: "stun:openuu-relay.1kb.ren:3478" },
];

const PROBE_MS = 650;
const CACHE_MS = 3 * 60_000;
const RETRY_MS = 20_000;

export function candidateType(candidate) {
  return /\btyp\s+(host|srflx|prflx|relay)\b/i.exec(candidate)?.[1].toLowerCase() || "unknown";
}

export function createStunSelector(servers = STUN_SERVERS, env = globalThis) {
  let active = null;
  let cached = null;
  const now = () => env.performance.now();

  const hasPair = (job) => new Set([...job.times.keys()].map((s) => s.provider)).size >= 2;

  function closeProbe(job, pc) {
    if (!job.pending.delete(pc)) return;
    pc.onicecandidate = null;
    try { pc.close(); } catch {}
  }

  function finish(job, save) {
    if (active !== job) return;
    active = null;
    env.clearTimeout(job.timer);
    for (const pc of job.pending.keys()) closeProbe(job, pc);
    if (save) {
      cached = {
        times: job.times,
        expires: now() + (hasPair(job) ? CACHE_MS : RETRY_MS),
      };
    }
  }

  function invalidate() {
    if (active) finish(active, false);
    cached = null;
  }
  env.addEventListener?.("offline", invalidate);
  env.addEventListener?.("online", invalidate);
  env.addEventListener?.("pagehide", invalidate);
  env.navigator?.connection?.addEventListener?.("change", invalidate);

  // A browser can omit candidate.url and redact the actual address. A separate
  // gatherer per provider makes the measurement independent of either field.
  // Only the time to the first srflx is retained, never a candidate or SDP.
  async function probe(job, server, pc) {
    try {
      pc.createDataChannel("stun");
      const offer = await pc.createOffer();
      if (active !== job) return;
      const start = now();
      pc.onicecandidate = ({ candidate }) => {
        if (active !== job || !job.pending.has(pc)) return;
        if (candidate) {
          if ((candidate.type || candidateType(candidate.candidate)) !== "srflx") return;
          job.times.set(server, now() - start);
        }
        closeProbe(job, pc);
        if (!job.pending.size || hasPair(job)) finish(job, true);
      };
      await pc.setLocalDescription(offer);
    } catch {
      closeProbe(job, pc);
      if (!job.pending.size) finish(job, true);
    }
  }

  function warmup() {
    if (active || cached?.expires > now() || !env.RTCPeerConnection || env.navigator?.onLine === false) return;
    const job = { pending: new Map(), times: new Map() };
    active = job;
    job.timer = env.setTimeout(() => finish(job, true), PROBE_MS);
    for (const server of servers) {
      try {
        const pc = new env.RTCPeerConnection({ iceServers: [{ urls: server.url }] });
        job.pending.set(pc, server);
      } catch {
        // WebRTC can be disabled by policy. Normal iroh connection still proceeds.
      }
    }
    for (const [pc, server] of job.pending) probe(job, server, pc);
    if (!job.pending.size) finish(job, true);
  }

  function urls() {
    const times = active?.times ?? (cached?.expires > now() ? cached.times : null);
    // During startup, an unfinished provider is preferable to one which has
    // already failed. Equal scores preserve the configured fallback order.
    const pending = new Set(active?.pending.values());
    const score = (s) => times?.get(s) ?? (pending.has(s) ? Number.MAX_SAFE_INTEGER : Infinity);
    const ranked = [...servers].sort((a, b) => score(a) - score(b));
    // A fast iroh handshake can beat the probe race. Keep all providers until
    // it finishes so a network blocking the usual STUN ports can still connect.
    const limit = active || !times?.size ? ranked.length : 2;
    return ranked
      .filter((s, i) => ranked.findIndex((entry) => entry.provider === s.provider) === i)
      .slice(0, limit)
      .map((s) => s.url);
  }

  return { warmup, urls, invalidate };
}

export const browserStun = createStunSelector();
