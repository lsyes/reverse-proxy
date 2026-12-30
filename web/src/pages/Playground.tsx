import { useEffect, useMemo, useRef, useState } from "react";
import { api, formatWindow, getToken } from "../api";
import { humanizeError } from "../errors";
import { Icon } from "../components/Icon";
import {
  Badge,
  Button,
  CopyButton,
  ErrorBanner,
  Field,
  PageHeader,
  Switch,
  useToast,
} from "../components/ui";
import type { ModelInfo } from "../types";

type Turn = {
  role: "user" | "assistant";
  content: string;
  reasoning?: string;
};

type Usage = {
  prompt_tokens?: number;
  completion_tokens?: number;
  total_tokens?: number;
};

const SUGGESTIONS = [
  "用一句话介绍你自己",
  "写一个 Rust Hello World",
  "解释 SSE 流式输出的工作原理",
];

export default function Playground() {
  const toast = useToast();
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [modelsError, setModelsError] = useState("");
  const [model, setModel] = useState("auto");
  const [system, setSystem] = useState("You are a helpful assistant.");
  const [prompt, setPrompt] = useState("");
  const [turns, setTurns] = useState<Turn[]>([]);
  const [stream, setStream] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [latency, setLatency] = useState<number | null>(null);
  const [usage, setUsage] = useState<Usage | null>(null);

  const abortRef = useRef<AbortController | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const nearBottom = useRef(true);
  const mountedRef = useRef(true);

  useEffect(() => {
    let alive = true;
    api<{ models: ModelInfo[] }>("/admin/api/models")
      .then((result) => {
        if (!alive) return;
        setModels(result.models);
        setModelsError("");
        setModel((current) =>
          result.models.some((item) => item.id === current)
            ? current
            : result.models[0]?.id || current
        );
      })
      .catch((cause) => {
        if (!alive) return;
        setModelsError(cause instanceof Error ? cause.message : "加载模型目录失败");
      });
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
    };
  }, []);

  const selectedModel = useMemo(
    () => models.find((item) => item.id === model) || null,
    [models, model]
  );

  useEffect(() => {
    if (!nearBottom.current) return;
    const node = scrollRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [turns]);

  const stop = () => {
    abortRef.current?.abort();
  };

  const clearConversation = () => {
    setTurns([]);
    setError("");
    setUsage(null);
    setLatency(null);
    nearBottom.current = true;
  };

  const send = async () => {
    const text = prompt.trim();
    if (!text || busy) return;
    const previousTurns = turns;
    const history: Turn[] = [...turns, { role: "user", content: text }];

    setPrompt("");
    setError("");
    setUsage(null);
    setLatency(null);
    setTurns([...history, { role: "assistant", content: "", reasoning: "" }]);
    setBusy(true);
    nearBottom.current = true;

    const started = performance.now();
    const controller = new AbortController();
    abortRef.current = controller;
    let partial = false;
    let accumulated = "";
    let thought = "";

    const messages = [
      ...(system.trim() ? [{ role: "system", content: system.trim() }] : []),
      ...history
        .filter((turn) => turn.role === "user" || turn.content.trim())
        .map((turn) => ({ role: turn.role, content: turn.content })),
    ];

    const syncAssistant = () => {
      setTurns((current) => {
        const copy = [...current];
        copy[copy.length - 1] = {
          role: "assistant",
          content: accumulated,
          reasoning: thought,
        };
        return copy;
      });
    };

    const handleEvent = (block: string) => {
      const dataLines = block
        .split(/\r?\n/)
        .filter((line) => line.startsWith("data:"))
        .map((line) => line.slice(5).trimStart());
      for (const data of dataLines) {
        if (!data || data === "[DONE]") continue;
        try {
          const value = JSON.parse(data);
          const delta = value?.choices?.[0]?.delta;
          if (delta?.content) {
            accumulated += delta.content;
            partial = true;
          }
          const reasoning = delta?.reasoning_content || delta?.reasoning;
          if (reasoning) {
            thought += reasoning;
            partial = true;
          }
          if (value?.usage) setUsage(value.usage);
          if (delta?.content || reasoning || value?.usage) syncAssistant();
        } catch {
          /* Ignore malformed keep-alive chunks from upstream. */
        }
      }
    };

    try {
      const response = await fetch("/v1/chat/completions", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${getToken()}`,
        },
        body: JSON.stringify({ model, messages, stream }),
        signal: controller.signal,
      });

      if (!response.ok) {
        const raw = await response.text();
        let message = raw;
        let errorType = "";
        try {
          const parsed = JSON.parse(raw);
          message = parsed?.error?.message || parsed?.message || raw;
          errorType = parsed?.error?.type || "";
        } catch {
          /* Use the raw response body. */
        }
        if (response.status === 401 && errorType === "authentication_error") {
          window.dispatchEvent(new CustomEvent("wb-unauthorized"));
        }
        throw new Error(humanizeError(message || `请求失败（HTTP ${response.status}）`));
      }

      if (stream) {
        const reader = response.body?.getReader();
        if (!reader) throw new Error("当前浏览器不支持流式读取响应");
        const decoder = new TextDecoder();
        let buffer = "";
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          const blocks = buffer.split(/\r?\n\r?\n/);
          buffer = blocks.pop() || "";
          blocks.forEach(handleEvent);
        }
        buffer += decoder.decode();
        if (buffer.trim()) handleEvent(buffer);
      } else {
        const payload = await response.json();
        const message = payload?.choices?.[0]?.message;
        accumulated = message?.content || "";
        thought = message?.reasoning_content || message?.reasoning || "";
        if (payload?.usage) setUsage(payload.usage);
        if (accumulated || thought) partial = true;
        syncAssistant();
      }

      setLatency(Math.round(performance.now() - started));
    } catch (cause) {
      if (!mountedRef.current) return;
      const aborted =
        (cause instanceof DOMException || cause instanceof Error) &&
        cause.name === "AbortError";
      if (aborted) {
        toast.info("已停止生成");
        if (!partial) {
          setTurns(previousTurns);
          setPrompt(text);
        }
      } else {
        const message = cause instanceof Error ? cause.message : "调用失败";
        setError(message);
        toast.error(message);
        if (!partial) {
          setTurns(previousTurns);
          setPrompt(text);
        }
      }
    } finally {
      setBusy(false);
      abortRef.current = null;
    }
  };

  const modelOptionLabel = (item: ModelInfo) =>
    item.name && item.name.trim().toLowerCase() !== item.id.toLowerCase()
      ? `${item.name} · ${item.id}`
      : item.id;

  return (
    <>
      <PageHeader
        eyebrow="Playground"
        title="调试台"
        description="直接在控制台验证模型、账号池与流式输出。"
        actions={
          <Badge tone="green" dot>
            使用管理令牌
          </Badge>
        }
      />

      <div className="playground-layout">
        <section className="card chat-card">
          <div className="chat-head">
            <div className="chat-head-copy">
              <span className="chat-avatar is-assistant">
                <Icon name="sparkles" size={18} />
              </span>
              <div>
                <h2>新对话</h2>
                <p>
                  {selectedModel?.name || model} · {stream ? "流式输出" : "非流式输出"}
                </p>
              </div>
            </div>
            <span className="chat-head-badge">
              <span className="status-dot is-online" />
              {models.length ? `${models.length} 个模型可选` : "模型目录加载中"}
            </span>
          </div>

          <div
            className="chat-scroll"
            ref={scrollRef}
            onScroll={(event) => {
              const node = event.currentTarget;
              nearBottom.current = node.scrollHeight - node.scrollTop - node.clientHeight < 90;
            }}
          >
            {turns.length === 0 ? (
              <div className="chat-empty">
                <span className="chat-empty-mark">
                  <Icon name="play" size={24} />
                </span>
                <h2>测试你的模型与账号池</h2>
                <p>发送一条消息，验证上游连通、流式输出与 Token 统计。</p>
                <div className="chat-suggestions">
                  {SUGGESTIONS.map((suggestion) => (
                    <button
                      type="button"
                      key={suggestion}
                      onClick={() => {
                        setPrompt(suggestion);
                        textareaRef.current?.focus();
                      }}
                    >
                      <span>{suggestion}</span>
                      <Icon name="arrowUpRight" size={15} />
                    </button>
                  ))}
                </div>
              </div>
            ) : (
              <div className="chat-messages">
                {turns.map((turn, index) => {
                  const isLast = index === turns.length - 1;
                  const isAssistant = turn.role === "assistant";
                  const isStreaming = busy && isLast && isAssistant;
                  return (
                    <article
                      className={`chat-message ${isAssistant ? "is-assistant" : "is-user"}`}
                      key={`${turn.role}-${index}`}
                    >
                      <span className={`chat-avatar ${isAssistant ? "is-assistant" : "is-user"}`}>
                        {isAssistant ? <Icon name="sparkles" size={16} /> : "你"}
                      </span>
                      <div className="chat-message-body">
                        <div className="chat-message-meta">
                          <strong>{isAssistant ? "Assistant" : "You"}</strong>
                          {isAssistant && turn.content && !isStreaming ? (
                            <CopyButton
                              text={turn.content}
                              label="复制回复"
                              compact
                              className="chat-copy"
                            />
                          ) : null}
                        </div>
                        {isAssistant && turn.reasoning ? (
                          <details className="chat-reasoning">
                            <summary>推理过程 · {turn.reasoning.length} 字符</summary>
                            <pre>{turn.reasoning}</pre>
                          </details>
                        ) : null}
                        <div className="chat-bubble">
                          {turn.content ? (
                            turn.content
                          ) : isStreaming ? (
                            <span className="typing" aria-label="正在生成">
                              <i />
                              <i />
                              <i />
                            </span>
                          ) : (
                            <span className="chat-placeholder">（空回复）</span>
                          )}
                        </div>
                      </div>
                    </article>
                  );
                })}
              </div>
            )}
          </div>

          {error ? (
            <div className="chat-error">
              <ErrorBanner message={error} />
            </div>
          ) : null}

          <div className="chat-composer">
            <textarea
              ref={textareaRef}
              rows={3}
              value={prompt}
              disabled={busy}
              placeholder="输入消息…"
              aria-label="消息内容"
              onChange={(event) => setPrompt(event.target.value)}
              onKeyDown={(event) => {
                if (
                  event.key === "Enter" &&
                  !event.shiftKey &&
                  !event.nativeEvent.isComposing
                ) {
                  event.preventDefault();
                  void send();
                }
              }}
            />
            <div className="composer-bar">
              <div className="composer-meta">
                {busy ? (
                  <Badge tone="blue">生成中</Badge>
                ) : (
                  <span className="composer-hint">Enter 发送 · Shift + Enter 换行</span>
                )}
                {latency !== null ? <span>{latency} ms</span> : null}
                {usage?.prompt_tokens !== undefined ? (
                  <span>
                    输入 {usage.prompt_tokens} · 输出 {usage.completion_tokens ?? 0}
                  </span>
                ) : null}
              </div>
              <div className="composer-actions">
                {busy ? (
                  <Button key="stop" variant="danger" icon="stop" onClick={stop}>
                    停止
                  </Button>
                ) : (
                  <Button
                    key="send"
                    variant="primary"
                    icon="send"
                    disabled={!prompt.trim()}
                    onClick={send}
                  >
                    发送
                  </Button>
                )}
              </div>
            </div>
          </div>
        </section>

        <aside className="card playground-config">
          <div className="config-head">
            <div>
              <span className="card-kicker">Settings</span>
              <h2>运行配置</h2>
            </div>
            <Icon name="settings" size={18} />
          </div>

          {modelsError ? <ErrorBanner message={modelsError} /> : null}

          <div className="config-section">
            <Field label="模型">
              <select
                value={model}
                disabled={busy || models.length === 0}
                onChange={(event) => setModel(event.target.value)}
              >
                {models.length === 0 ? <option value="auto">auto</option> : null}
                {models.map((item) => (
                  <option value={item.id} key={item.id}>
                    {modelOptionLabel(item)}
                  </option>
                ))}
              </select>
            </Field>
            {selectedModel ? (
              <div className="config-model-meta">
                <div className="model-tags">
                  {selectedModel.supports_tools ? <Badge tone="blue">工具</Badge> : null}
                  {selectedModel.supports_reasoning ? <Badge tone="violet">推理</Badge> : null}
                  {selectedModel.supports_images ? <Badge tone="green">视觉</Badge> : null}
                </div>
                <span>
                  {formatWindow(selectedModel.context_window)} 上下文 ·{" "}
                  {formatWindow(selectedModel.max_output_tokens)} 输出
                </span>
              </div>
            ) : null}
          </div>

          <div className="config-section">
            <Switch
              checked={stream}
              disabled={busy}
              onChange={setStream}
              label="流式输出"
              description="以 SSE 方式逐段显示回复，更接近真实客户端体验。"
            />
          </div>

          <div className="config-section">
            <Field label="System Prompt" hint="仅影响后续发送的消息。">
              <textarea
                rows={5}
                value={system}
                disabled={busy}
                placeholder="描述模型的角色、语气与任务边界…"
                onChange={(event) => setSystem(event.target.value)}
              />
            </Field>
          </div>

          <div className="config-note">
            <Icon name="shield" size={16} />
            <span>调试请求使用管理令牌调用本代理，会计入请求统计与账号积分消耗。</span>
          </div>

          <Button
            variant="ghost"
            block
            icon="trash"
            disabled={busy || turns.length === 0}
            onClick={clearConversation}
          >
            清空当前对话
          </Button>
        </aside>
      </div>
    </>
  );
}
