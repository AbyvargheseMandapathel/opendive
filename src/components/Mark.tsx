// The OpenDive mark: a paper-plane cursor that changes colour and glyph with state.
export type BuddyState = "idle" | "listening" | "thinking" | "working" | "waiting" | "paused" | "error" | "done";

export const STATE_WORD: Record<BuddyState, string> = {
  idle: "",
  listening: "Listening",
  thinking: "Thinking",
  working: "Working",
  waiting: "Waiting for you",
  paused: "Paused",
  error: "Error",
  done: "Done",
};

const PATH = "M6 28 L58 6 L42 58 L31 38 Z";

export function Mark({ state = "idle", size = 22 }: { state?: BuddyState; size?: number }) {
  const grad = state === "waiting" || state === "paused" ? "hold" : state === "error" ? "cut" : "accent";
  return (
    <svg className={`mark-svg mark-${state}`} width={size} height={size} viewBox="0 0 64 64" aria-hidden>
      <defs>
        <linearGradient id="g-accent" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#8fa0ff" />
          <stop offset=".55" stopColor="#6366f1" />
          <stop offset="1" stopColor="#4338ca" />
        </linearGradient>
        <linearGradient id="g-hold" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#ffd36b" />
          <stop offset=".55" stopColor="#ffbb2e" />
          <stop offset="1" stopColor="#e8a010" />
        </linearGradient>
        <linearGradient id="g-cut" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#ff7f98" />
          <stop offset=".55" stopColor="#ff5577" />
          <stop offset="1" stopColor="#e3365a" />
        </linearGradient>
      </defs>
      <path d={PATH} fill={`url(#g-${grad})`} stroke="#fff" strokeOpacity=".95" strokeWidth="3" strokeLinejoin="round" />
      <path d="M58 6 L31 38" stroke="#fff" strokeOpacity=".55" strokeWidth="2.4" strokeLinecap="round" />
      {state === "paused" && (
        <g fill="#fff">
          <rect x="32" y="22" width="4" height="13" rx="1.4" />
          <rect x="40" y="22" width="4" height="13" rx="1.4" />
        </g>
      )}
      {state === "error" && (
        <g fill="#fff">
          <rect x="36" y="19" width="4.5" height="12" rx="2" />
          <circle cx="38.2" cy="37" r="2.8" />
        </g>
      )}
      {state === "done" && (
        <path d="M30 30 L37 37 L47 22" fill="none" stroke="#fff" strokeWidth="5" strokeLinecap="round" strokeLinejoin="round" />
      )}
    </svg>
  );
}
