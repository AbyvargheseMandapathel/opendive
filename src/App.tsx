import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Mark, STATE_WORD, type BuddyState } from "./components/Mark";

type Mode = "dry-run" | "background" | "drive";
interface Step { text: string; ms: number; status?: string }
const VOICE_MODELS = [{ id: "tiny.en", label: "Tiny", mb: 75 }, { id: "base.en", label: "Base", mb: 148 }, { id: "small.en", label: "Small", mb: 466 }];
interface Cfg { backend: "cli" | "api" | "other"; cli_model: string; api_model: string; vision: boolean; decision: "off" | "auto" | "jev" | "api" | "cli" | "local"; decision_model: string; local_url: string; voice_engine: "windows" | "local"; voice_model: string; voice_models_installed: string[]; cli_found: string | null; has_api_key: boolean; has_jev_key: boolean; provider: string; provider_model: string; provider_url: string; has_provider_key: boolean }
type VoiceEvent =
  | { kind: "listening" }
  | { kind: "partial"; text: string }
  | { kind: "final"; text: string }
  | { kind: "empty" }
  | { kind: "error"; message: string };
type SessionState = "ready" | "running" | "reviewing" | "paused" | "stopping";
type PlanEvent = { generation?: number } & (
  | { kind: "step"; text: string; ms: number; status: string }
  | { kind: "confirm"; reason: string; text: string }
  | { kind: "note"; text: string }
  | { kind: "done"; ms: number }
  | { kind: "error"; message: string });
interface RunResult { matched: boolean; heard: string; steps: Step[]; error: string | null }
interface Run {
  id: number;
  title: string;
  phase: "running" | "done" | "error" | "unmatched";
  steps: Step[];
  shown: number; // steps revealed so far
  note?: string;
  elapsed: number;
}


// ?demo=<name> pre-fills the UI with sample data. Used to render README screenshots.
const DEMO = typeof location !== "undefined" ? new URLSearchParams(location.search).get("demo") : null;
const DEMO_CFG: Cfg = {
  backend: "cli", cli_model: "haiku", api_model: "claude-haiku-5-5", vision: true, decision: "auto",
  provider: "openai", provider_model: "", provider_url: "", has_provider_key: false,
  decision_model: "claude-haiku-5-5", local_url: "http://127.0.0.1:11434/v1",
  cli_found: "C:\\Users\\you\\.vscode\\extensions\\claude-code\\claude.exe", has_api_key: true, has_jev_key: false, voice_engine: "windows", voice_model: "base.en", voice_models_installed: [],
};
const mk = (title: string, phase: Run["phase"], steps: Step[], note?: string, elapsed = 0): Run => ({ id: 1, title, phase, steps, shown: 999, note, elapsed });
const DEMO_RUNS: Record<string, Run> = {
  instant: mk("scroll down", "done", [{ text: "Heard \u201cscroll down\u201d", ms: 0.4, status: "ok" }, { text: "Scrolled down 3 notches", ms: 2, status: "ok" }], undefined, 0),
  plan: mk("click the Start button", "done", [
    { text: "Heard \u201cclick the Start button\u201d", ms: 0.6, status: "ok" },
    { text: "Looked at the screen (1280\u00d7720)", ms: 1900, status: "ok" },
    { text: "Plan started", ms: 4300, status: "ok" },
    { text: "Clicked at 381, 700", ms: 4310, status: "ok" },
    { text: "Checked: task complete (640 ms)", ms: 5900, status: "ok" },
  ], undefined, 6.2),
  confirm: mk("close this window", "running", [
    { text: "Heard \u201cclose this window\u201d", ms: 0.5, status: "ok" },
    { text: "Plan started", ms: 4200, status: "ok" },
  ]),
  pillwork: mk("open notepad", "running", [{ text: "Looked at the screen (1280\u00d7720)", ms: 1900, status: "ok" }]),
  pilldone: mk("scroll down", "done", [{ text: "Scrolled down 3 notches", ms: 2, status: "ok" }]),
  error: mk("Voice", "error", [], "Turn on Online speech recognition: Windows Settings > Privacy & security > Speech."),
};

const MODES: { id: Mode; label: string; blurb: string }[] = [
  { id: "dry-run", label: "Dry-run", blurb: "Shows what would run. Nothing is touched." },
  { id: "background", label: "Background", blurb: "Runs like Drive for now. True background input is coming." },
  { id: "drive", label: "Drive", blurb: "Controls the focused app with real mouse and keyboard input." },
];

const fmt = (ms: number) => (ms < 1 ? "<1 ms" : ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`);
const clock = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;

function StatesStrip() {
  const all: BuddyState[] = ["idle", "listening", "thinking", "working", "waiting", "paused", "error", "done"];
  return (
    <div className="strip">
      {all.map((st) => (
        <div key={st} className="strip-cell">
          <Mark state={st} size={44} />
          <span>{st[0].toUpperCase() + st.slice(1)}</span>
        </div>
      ))}
    </div>
  );
}

export default function App() {
  if (DEMO === "states") return <StatesStrip />;
  const [text, setText] = useState(DEMO === "listening" || DEMO === "pilllisten" ? "open notepad and type hello" : "");
  const [mode, setMode] = useState<Mode>(DEMO === "plan" ? "drive" : DEMO === "dry" ? "dry-run" : "drive");
  const [run, setRun] = useState<Run | null>(DEMO ? DEMO_RUNS[DEMO] ?? null : null);
  const [history, setHistory] = useState<Run[]>([]);
  const [busy, setBusy] = useState(false);
  const [view, setView] = useState<"main" | "settings">(DEMO === "settings" ? "settings" : "main");
  const [cfg, setCfg] = useState<Cfg | null>(DEMO ? DEMO_CFG : null);
  const [confirm, setConfirm] = useState<{ reason: string; text: string } | null>(DEMO === "confirm" ? { reason: "Alt+F4 closes the current window", text: "press alt+f4" } : null);
  const planId = useRef(0);
  const genRef = useRef(0);
  const [session, setSession] = useState<SessionState>("ready");
  const [listening, setListening] = useState(DEMO === "listening" || DEMO === "pilllisten");
  const [expanded, setExpanded] = useState(DEMO ? !DEMO.startsWith("pill") : false);
  const [flash, setFlash] = useState(DEMO === "pilldone");
  const submitRef = useRef<(phrase?: string) => void>(() => {});
  const inputRef = useRef<HTMLInputElement>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const nextId = useRef(1);

  // The native window always matches the page: a small pill, or the full panel.
  useLayoutEffect(() => {
    const el = rootRef.current!;
    const fit = () => {
      const r = el.getBoundingClientRect();
      invoke("set_layout", { expanded, width: Math.ceil(r.width), height: Math.ceil(r.height) }).catch(() => {});
    };
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    fit();
    return () => ro.disconnect();
  }, [expanded]);

  // Drag the pill to move it; a plain click opens the panel.
  const pillDown = (e: React.MouseEvent) => {
    if (e.button !== 0) return;
    const sx = e.clientX, sy = e.clientY;
    let dragged = false;
    const off = () => { window.removeEventListener("mousemove", move); window.removeEventListener("mouseup", up); };
    const move = (m: MouseEvent) => {
      if (!dragged && Math.hypot(m.clientX - sx, m.clientY - sy) > 4) {
        dragged = true; off();
        void getCurrentWindow().startDragging();
      }
    };
    const up = () => { off(); if (!dragged) setExpanded(true); };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  const collapseNow = useCallback(() => {
    setExpanded(false);
    invoke("collapse_window").catch(() => {});
  }, []);

  useEffect(() => {
    const focusInput = () => setTimeout(() => { inputRef.current?.focus(); inputRef.current?.select(); }, 60);
    const a = listen("expand", () => { setExpanded(true); focusInput(); });
    const b = listen("collapse", () => setExpanded(false));
    return () => { void a.then((f) => f()); void b.then((f) => f()); };
  }, []);

  useEffect(() => {
    if (expanded) inputRef.current?.focus();
  }, [expanded]);

  // Esc tucks the panel away when nothing is running (while running, Esc stops the run).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && expanded && !busy && !listening) collapseNow();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [expanded, busy, listening, collapseNow]);

  // "Done" lingers on the pill for a few seconds.
  useEffect(() => {
    if (run?.phase !== "done" || DEMO) return;
    setFlash(true);
    const t = setTimeout(() => setFlash(false), 4000);
    return () => clearTimeout(t);
  }, [run?.phase, run?.id]);

  useEffect(() => {
    if (!DEMO) invoke<Cfg>("get_settings").then(setCfg).catch(() => {});
    const ses = listen<{ state: SessionState; generation: number }>("session", ({ payload }) => {
      setSession(payload.state);
      if (payload.generation > genRef.current) genRef.current = payload.generation;
    });
    const un = listen<PlanEvent>("plan", ({ payload: e }) => {
      // An event from an older run than the newest one is stale: ignore it.
      if (e.generation !== undefined && e.generation < genRef.current) return;
      const id = planId.current;
      const upd = (f: (r: Run) => Run) => setRun((r) => (r && r.id === id ? f(r) : r));
      if (e.kind === "step") upd((r) => ({ ...r, steps: [...r.steps, { text: e.text, ms: e.ms, status: e.status }], shown: 999 }));
      else if (e.kind === "confirm") setConfirm({ reason: e.reason, text: e.text });
      else if (e.kind === "note") upd((r) => ({ ...r, note: e.text }));
      else if (e.kind === "error") upd((r) => ({ ...r, phase: "error", note: e.message }));
      else if (e.kind === "done") { setConfirm(null); upd((r) => ({ ...r, phase: r.phase === "error" ? "error" : "done", elapsed: e.ms / 1000 })); }
    });
    return () => { void un.then((f) => f()); void ses.then((f) => f()); };
  }, []);

  useEffect(() => {
    const un = listen<VoiceEvent>("voice", ({ payload: e }) => {
      if (e.kind === "listening") { setListening(true); setText(""); }
      else if (e.kind === "partial") setText(e.text);
      else if (e.kind === "final") { setListening(false); setText(e.text); submitRef.current(e.text); }
      else if (e.kind === "empty") {
        setListening(false); setText("");
        setRun({ id: nextId.current++, title: "Voice", phase: "error", steps: [], shown: 0, elapsed: 0, note: "I did not catch anything. Check that your microphone is the default input and not muted (Settings > System > Sound > Input), then try again." });
      }
      else {
        setListening(false);
        setRun({ id: nextId.current++, title: "Voice", phase: "error", steps: [], shown: 0, elapsed: 0, note: e.message });
      }
    });
    return () => void un.then((f) => f());
  }, []);

  // Reveal steps one by one.
  useEffect(() => {
    if (!run || run.phase !== "running" || run.shown >= run.steps.length) return;
    const t = setTimeout(() => setRun((r) => (r ? { ...r, shown: r.shown + 1 } : r)), 140);
    return () => clearTimeout(t);
  }, [run]);

  const buddy: BuddyState = listening ? "listening" : session === "paused" ? "paused" : busy ? "working" : !run ? "idle" : run.phase === "error" || run.phase === "unmatched" ? "error" : run.phase === "done" ? "done" : "working";
  const status: BuddyState = listening ? "listening" : busy ? "working" : run?.phase === "unmatched" ? "waiting" : buddy;

  const submit = useCallback(async (override?: string) => {
    const phrase = (override ?? text).trim();
    if (!phrase || busy) return;
    setBusy(true);
    const id = nextId.current++;
    const t0 = performance.now();
    if (run) setHistory((h) => [run, ...h].slice(0, 4));
    setRun({ id, title: phrase, phase: "running", steps: [], shown: 0, elapsed: 0 });
    try {
      const res = await invoke<RunResult>("run_text", { text: phrase, mode });
      const elapsed = (performance.now() - t0) / 1000;
      if (!res.matched) {
        planId.current = id;
        setText("");
        setRun({ id, title: phrase, phase: "running", steps: [{ text: `Heard \u201c${phrase}\u201d`, ms: elapsed * 1000, status: "ok" }], shown: 999, elapsed: 0 });
        await invoke("plan_text", { text: phrase, mode });
        return;
      } else {
        setRun({ id, title: res.heard, phase: res.error ? "error" : "done", steps: res.steps, shown: 0, elapsed, note: res.error ?? undefined });
        // finish revealing even though phase is no longer "running"
        res.steps.forEach((_, i) => setTimeout(() => setRun((r) => (r && r.id === id ? { ...r, shown: i + 1 } : r)), 140 * (i + 1)));
      }
      setText("");
    } catch (e) {
      setRun({ id, title: phrase, phase: "error", steps: [], shown: 0, elapsed: 0, note: String(e) });
    } finally {
      setBusy(false);
      inputRef.current?.focus();
    }
  }, [text, mode, busy, run]);
  submitRef.current = submit;

  const working = busy || run?.phase === "running";
  const lastStep = run?.steps.at(-1)?.text;
  const pillText = listening ? (text || "Listening\u2026")
    : working ? (confirm ? "Waiting for you" : lastStep ?? "Working\u2026")
    : run?.phase === "error" ? "Something went wrong"
    : flash ? "Done"
    : "OpenDive";
  const pillClass = listening ? "listening" : working ? "working" : run?.phase === "error" ? "error" : flash ? "done" : "idle";

  const blurb = MODES.find((m) => m.id === mode)!.blurb;

  return (
    <div className="shell notch" ref={rootRef}>
      {!expanded ? (
        <div className={`pill ${pillClass}`} role="button" title="Click to open, drag to move" onMouseDown={pillDown}>
          <Mark state={buddy} size={18} />
          <span className="pill-text">{pillText}</span>
          {(working || listening) && <i className="pill-dots"><b /><b /><b /></i>}
        </div>
      ) : (
      <div className="popover">
        <header data-tauri-drag-region>
          <div className="brand" data-tauri-drag-region>
            <Mark state={buddy} size={22} />
            <span className="title">OpenDive</span>
          </div>
          <div className="status">
            {status !== "idle" && (
              <>
                <i className={`dot dot-${status}`} />
                <span>{STATE_WORD[status]}</span>
              </>
            )}
          </div>
          <button className="icon-btn" title="Settings" onClick={() => setView(view === "main" ? "settings" : "main")}>
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round"><circle cx="12" cy="12" r="3" /><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z" /></svg>
          </button>
          <button className="icon-btn" title="Collapse to the notch (Esc)" onClick={collapseNow}>
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
              <path d="M6 12h12" />
            </svg>
          </button>
        </header>

        {view === "settings" && cfg ? (
          <SettingsPanel cfg={cfg} onSaved={(c) => { setCfg(c); setView("main"); }} />
        ) : (<>
        <form className="field" onSubmit={(e) => { e.preventDefault(); void submit(); }}>
          <button type="button" className={`mic ${listening ? "live" : ""}`} title={listening ? "Stop listening" : "Talk (Ctrl+Shift+Space)"} onClick={() => invoke(listening ? "stop_listening" : "start_listening")}>
            <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor"><rect x="9" y="3" width="6" height="12" rx="3" /><path d="M5 11a7 7 0 0 0 14 0M12 18v3" stroke="currentColor" strokeWidth="2" fill="none" strokeLinecap="round" /></svg>
          </button>
          <input
            ref={inputRef}
            value={text}
            onChange={(e) => setText(e.target.value)}
            placeholder={listening ? "Listening…" : "Ask OpenDive to do something"}
            spellCheck={false}
            autoComplete="off"
          />
          <kbd>^⇧Space</kbd>
        </form>

        <div className="segments" role="tablist">
          {MODES.map((m) => (
            <button key={m.id} role="tab" aria-selected={mode === m.id} className={mode === m.id ? "on" : ""} onClick={() => setMode(m.id)}>
              {m.label}
            </button>
          ))}
        </div>
        <p className="blurb">{blurb}</p>

        <hr />

        {run ? (
          <section>
            <h6>Now</h6>
            <RunCard run={run} busy={busy || run.phase === "running"} confirm={confirm} session={session} />
          </section>
        ) : (
          <section className="empty">
            <h6>Try</h6>
            <ul>
              {["scroll down", "next tab", "press ctrl+t", "type hello world", "zoom in"].map((s) => (
                <li key={s}><button onClick={() => { setText(s); inputRef.current?.focus(); }}>{s}</button></li>
              ))}
            </ul>
          </section>
        )}

        {history.length > 0 && (
          <section>
            <h6>Earlier</h6>
            <ul className="history">
              {history.map((h) => (
                <li key={h.id}>
                  <span className={`mini ${h.phase}`} />
                  <span className="t">{h.title}</span>
                  <span className="mono dim">{h.steps.at(-1) ? fmt(h.steps.at(-1)!.ms) : ""}</span>
                </li>
              ))}
            </ul>
          </section>
        )}
        </>)}
      </div>
      )}
    </div>
  );
}

function RunCard({ run, busy, confirm, session }: { run: Run; busy: boolean; confirm: { reason: string; text: string } | null; session: SessionState }) {
  const failed = run.phase === "error" || run.phase === "unmatched";
  // Steps stay hidden until you ask for them; confirmations and errors always show.
  const [showSteps, setShowSteps] = useState(DEMO === "plan" || DEMO === "instant");
  const last = run.steps.slice(0, run.shown).at(-1);
  return (
    <div className="card">
      <div className="card-head">
        <strong className="card-title">{run.title}</strong>
        <span className="mono dim">{clock(run.elapsed)}</span>
        <button className="link" onClick={() => setShowSteps((v) => !v)}>{showSteps ? "Hide steps" : `Steps (${run.shown})`}</button>
        <button className="stop" disabled={!busy || session === "stopping"} onClick={() => invoke("cancel_run")}><i />{session === "stopping" ? "Stopping\u2026" : "Stop"}</button>
      </div>
      {!showSteps && last && !confirm && !failed && <div className="summary">{last.text}</div>}
      <ol className="steps">
        {showSteps && run.steps.slice(0, run.shown).map((s, i) => (
          <li key={i} className={`done ${s.status ?? ""}`}>
            <span className={`mark ${s.status === "blocked" ? "bang" : ""}`}>{s.status === "blocked" ? "!" : <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3.2" strokeLinecap="round" strokeLinejoin="round"><path d="M5 12.5l4.5 4.5L19 7" /></svg>}</span>
            <span className="label">{s.text}</span>
            <span className="mono dim">{fmt(s.ms)}</span>
          </li>
        ))}
        {showSteps && run.phase === "running" && !confirm && (
          <li className="active"><span className="mark ring" /><span className="label strong">Working</span></li>
        )}
        {session === "paused" && busy && (
          <li className="confirm">
            <div className="confirm-box">
              <strong>Paused</strong>
              <p>You moved the mouse, so I stopped. Resume and I will look at the screen again, or stop here.</p>
              <div className="confirm-actions">
                <button className="btn primary" onClick={() => invoke("resume_run")}>Resume</button>
                <button className="btn" onClick={() => invoke("cancel_run")}>Stop</button>
              </div>
            </div>
          </li>
        )}
        {confirm && (
          <li className="confirm">
            <div className="confirm-box">
              <strong>Allow {confirm.text}?</strong>
              <p>{confirm.reason}</p>
              <div className="confirm-actions">
                <button className="btn primary" onClick={() => invoke("answer_confirm", { allow: true })}>Allow</button>
                <button className="btn" onClick={() => invoke("answer_confirm", { allow: false })}>Skip</button>
              </div>
            </div>
          </li>
        )}
        {failed && !confirm && (
          <li className="fail">
            <span className="mark bang">!</span>
            <span className="label">{run.note ?? "Something went wrong"}</span>
            {run.note?.includes("Online speech") && <button className="btn" onClick={() => invoke("open_privacy_settings", { page: "speech" })}>Open settings</button>}
            {run.note?.includes("microphone") && <button className="btn" onClick={() => invoke("open_privacy_settings", { page: "microphone" })}>Open settings</button>}
          </li>
        )}
      </ol>
    </div>
  );
}

function SettingsPanel({ cfg, onSaved }: { cfg: Cfg; onSaved: (c: Cfg) => void }) {
  const [backend, setBackend] = useState(cfg.backend);
  const [cliModel, setCliModel] = useState(cfg.cli_model);
  const [apiModel, setApiModel] = useState(cfg.api_model);
  const [vision, setVision] = useState(cfg.vision);
  const [decision, setDecision] = useState(cfg.decision);
  const [decisionModel, setDecisionModel] = useState(cfg.decision_model);
  const [localUrl, setLocalUrl] = useState(cfg.local_url);
  const [voiceEngine, setVoiceEngine] = useState(cfg.voice_engine);
  const [voiceModel, setVoiceModel] = useState(cfg.voice_model);
  const [have, setHave] = useState<string[]>(cfg.voice_models_installed);
  const voiceModelRef = useRef(voiceModel);
  voiceModelRef.current = voiceModel;
  const [dl, setDl] = useState<{ stage: string; pct: number; error?: string | null } | null>(null);
  useEffect(() => {
    const un = listen<{ stage: string; pct: number; error: string | null }>("voice-model", ({ payload }) => {
      setDl(payload);
      if (payload.stage === "ready") { setHave((h) => (h.includes(voiceModelRef.current) ? h : [...h, voiceModelRef.current])); setVoiceEngine("local"); }
    });
    return () => void un.then((f) => f());
  }, []);
  const [key, setKey] = useState("");
  const [jevKey, setJevKey] = useState("");
  const [provider, setProvider] = useState(cfg.provider);
  const [providerModel, setProviderModel] = useState(cfg.provider_model);
  const [providerUrl, setProviderUrl] = useState(cfg.provider_url);
  const [providerKey, setProviderKey] = useState("");
  const [err, setErr] = useState("");
  const save = async () => {
    try {
      onSaved(await invoke<Cfg>("save_settings", { backend, cliModel, apiModel, vision, decision, decisionModel, localUrl, voiceEngine, voiceModel, apiKey: key ? key : null, jevKey: jevKey ? jevKey : null, provider, providerModel, providerUrl, providerKey: providerKey ? providerKey : null }));
    } catch (e) { setErr(String(e)); }
  };
  return (
    <section className="settings">
      <h6>Planner</h6>
      <div className="segments">
        <button className={backend === "cli" ? "on" : ""} onClick={() => setBackend("cli")}>Claude CLI</button>
        <button className={backend === "api" ? "on" : ""} onClick={() => setBackend("api")}>Anthropic API</button>
        <button className={backend === "other" ? "on" : ""} onClick={() => setBackend("other")}>Other</button>
      </div>
      {backend === "other" ? (
        <>
          <p className="blurb">OpenAI, DeepSeek, Gemini, Ollama (local, no key) or any OpenAI-compatible server. Keys go in Windows Credential Manager.</p>
          <div className="segments">
            {["openai", "deepseek", "gemini", "ollama", "custom"].map((p) => (
              <button key={p} className={provider === p ? "on" : ""} onClick={() => setProvider(p)}>{p}</button>
            ))}
          </div>
          <label>Model<input value={providerModel} placeholder="default for this provider" onChange={(e) => setProviderModel(e.target.value)} spellCheck={false} /></label>
          {provider === "custom" && <label>Server address<input value={providerUrl} placeholder="http://127.0.0.1:8000/v1" onChange={(e) => setProviderUrl(e.target.value)} spellCheck={false} /></label>}
          {provider !== "ollama" && <label>API key<input type="password" value={providerKey} placeholder={cfg.has_provider_key && cfg.provider === provider ? "Saved. Paste to replace." : "key"} onChange={(e) => setProviderKey(e.target.value)} /></label>}
        </>
      ) : backend === "cli" ? (
        <>
          <p className="blurb">Uses your Claude login. No key needed. About 5 s to start each request.</p>
          <label>Model<input value={cliModel} onChange={(e) => setCliModel(e.target.value)} spellCheck={false} /></label>
          <p className={`hint ${cfg.cli_found ? "ok" : "bad"}`}>{cfg.cli_found ? `Found: ${cfg.cli_found}` : "Claude CLI not found. Install Claude Code."}</p>
        </>
      ) : (
        <>
          <p className="blurb">Fastest. The key is stored in Windows Credential Manager.</p>
          <label>Model<input value={apiModel} onChange={(e) => setApiModel(e.target.value)} spellCheck={false} /></label>
          <label>API key<input type="password" value={key} placeholder={cfg.has_api_key ? "Saved. Paste to replace." : "sk-ant-..."} onChange={(e) => setKey(e.target.value)} /></label>
        </>
      )}
      <label className="check">
        <input type="checkbox" checked={vision} onChange={(e) => setVision(e.target.checked)} />
        <span>Let the model see my screen</span>
      </label>
      <p className="hint">{vision ? "A screenshot of your main display is sent to the model provider on every step, so it can click what it sees. Turn this off to plan from your words only." : "Off: the model plans from your words only and cannot click on-screen buttons."}</p>
      <h6 className="sub">Voice</h6>
      <div className="segments">
        <button className={voiceEngine === "windows" ? "on" : ""} onClick={() => setVoiceEngine("windows")}>Windows</button>
        <button className={voiceEngine === "local" ? "on" : ""} onClick={() => setVoiceEngine("local")}>Offline (Whisper)</button>
      </div>
      {voiceEngine === "windows" ? (
        <p className="hint">Uses the built-in Windows recognizer. It needs Online speech recognition turned on in Windows settings.</p>
      ) : (
        <>
          <p className="blurb">Model. Bigger is more accurate and slower.</p>
          <div className="segments">
            {VOICE_MODELS.map((m) => (
              <button key={m.id} className={voiceModel === m.id ? "on" : ""} onClick={() => { setVoiceModel(m.id); setDl(null); }}>{m.label} {m.mb} MB{have.includes(m.id) ? " \u2713" : ""}</button>
            ))}
          </div>
          {have.includes(voiceModel) ? (
            <p className="hint ok">Installed. Speech is transcribed on this PC, nothing is uploaded.</p>
          ) : dl && dl.stage !== "failed" && dl.stage !== "ready" ? (
            <p className="hint">Downloading {dl.stage === "engine" ? "speech engine" : "speech model"}\u2026 {dl.pct}%</p>
          ) : (
            <>
              <p className="hint">{dl?.error ? `Download failed: ${dl.error}` : "Not downloaded yet. Works without internet once installed."}</p>
              <button className="btn" onClick={() => invoke("download_voice_model", { name: voiceModel })}>Download {voiceModel}</button>
            </>
          )}
        </>
      )}
      <h6 className="sub">Fast check model</h6>
      <div className="segments">
        {([["auto", "Auto"], ["jev", "Jev"], ["api", "Anthropic"], ["cli", "CLI"], ["local", "Local"], ["off", "Off"]] as const).map(([d, label]) => (
          <button key={d} className={decision === d ? "on" : ""} onClick={() => setDecision(d)}>{label}</button>
        ))}
      </div>
      <p className="hint">{{
        auto: "Uses Jev if you saved a key, else Anthropic if you saved a key, else your Claude CLI login. After each step, and once more at the end, it looks at the screen and says whether the task is really done.",
        jev: "Jev (TypeSafe AI) answers yes or no with a probability. A screenshot is sent to TypeSafe on each check. Falls back to the Claude CLI when unsure or unavailable.",
        api: "Haiku via your Anthropic key. Falls back to the Claude CLI if the key is missing.",
        cli: "Your Claude CLI login does the check. No key needed, about 5 s per check.",
        local: "A local vision model (Ollama, LM Studio) does the check offline.",
        off: "Off: the planner decides when a task is finished and nothing is verified.",
      }[decision]}</p>
      {(decision === "auto" || decision === "jev") && (
        <label>Jev API key<input type="password" value={jevKey} placeholder={cfg.has_jev_key ? "Saved. Paste to replace." : "from console.typesafe.ai"} onChange={(e) => setJevKey(e.target.value)} /></label>
      )}
      {(decision === "api" || decision === "local") && (
        <label>Model<input value={decisionModel} onChange={(e) => setDecisionModel(e.target.value)} spellCheck={false} /></label>
      )}
      {decision === "local" && (
        <label>Server URL<input value={localUrl} onChange={(e) => setLocalUrl(e.target.value)} spellCheck={false} /></label>
      )}
      {err && <p className="hint bad">{err}</p>}
      <div className="confirm-actions"><button className="btn primary" onClick={save}>Save</button></div>
      <p className="hint">Esc stops a run at any time.</p>
    </section>
  );
}
