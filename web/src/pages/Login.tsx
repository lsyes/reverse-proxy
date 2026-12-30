import { useState, type FormEvent } from "react";
import { ApiError, post } from "../api";
import { Icon } from "../components/Icon";
import { Button, ErrorBanner, Field, IconButton } from "../components/ui";

export function Login({
  onLogin,
  initialError,
}: {
  onLogin: (token: string) => void;
  initialError?: string;
}) {
  const [value, setValue] = useState("");
  const [error, setError] = useState(initialError || "");
  const [busy, setBusy] = useState(false);
  const [visible, setVisible] = useState(false);

  const submit = async (event?: FormEvent) => {
    event?.preventDefault();
    const token = value.trim();
    if (!token || busy) return;
    setBusy(true);
    setError("");
    try {
      await post<{ ok: boolean }>("/admin/api/login", { token });
      onLogin(token);
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        setError("管理令牌不正确，请检查后重试。");
      } else {
        setError(cause instanceof Error ? cause.message : "登录失败，请稍后重试。");
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-screen">
      <section className="login-art" aria-hidden="true">
        <div className="login-art-grid" />
        <div className="login-art-top">
          <span className="login-brand-mark">
            <span>W</span>
            <i />
          </span>
          <span className="login-brand-copy">
            <strong>WorkBuddy</strong>
            <small>Proxy Console</small>
          </span>
        </div>

        <div className="login-art-copy">
          <span className="login-kicker">CONTROL PLANE · 01</span>
          <h1>
            多账号接入，
            <br />
            <em>一处掌控。</em>
          </h1>
          <p>
            把 WorkBuddy 账号池、模型目录与客户端密钥收进一个安静、可靠的控制台。
            为 OpenAI 与 Anthropic 兼容工作流提供稳定出口。
          </p>
        </div>

        <div className="login-graphic">
          <span className="login-ring ring-one" />
          <span className="login-ring ring-two" />
          <span className="login-ring ring-three" />
          <span className="login-core">
            <Icon name="bolt" size={24} />
          </span>
          <span className="login-float float-one">
            <span className="status-dot is-online" />
            OpenAI API
          </span>
          <span className="login-float float-two">
            <span className="status-dot is-online" />
            Anthropic API
          </span>
          <span className="login-float float-three">
            <Icon name="shield" size={14} />
            SSE Streaming
          </span>
        </div>

        <div className="login-features">
          <div>
            <Icon name="rotate" size={18} />
            <span>
              <strong>智能轮换</strong>
              <small>失败冷却与自动重试</small>
            </span>
          </div>
          <div>
            <Icon name="gift" size={18} />
            <span>
              <strong>积分与签到</strong>
              <small>额度到期提前感知</small>
            </span>
          </div>
          <div>
            <Icon name="lock" size={18} />
            <span>
              <strong>本地优先</strong>
              <small>凭据只留在你的机器</small>
            </span>
          </div>
        </div>
      </section>

      <section className="login-form-side">
        <div className="login-mobile-brand">
          <span className="login-brand-mark is-light">
            <span>W</span>
            <i />
          </span>
          <span className="login-brand-copy">
            <strong>WorkBuddy</strong>
            <small>Proxy Console</small>
          </span>
        </div>

        <div className="login-form-card">
          <span className="eyebrow">Administrator access</span>
          <h2>欢迎回来</h2>
          <p className="login-lede">输入管理令牌，进入网关控制台。</p>

          <form className="login-form" onSubmit={submit}>
            <Field label="管理令牌">
              <div className="password-field">
                <input
                  type={visible ? "text" : "password"}
                  value={value}
                  autoFocus
                  autoComplete="current-password"
                  spellCheck={false}
                  placeholder="wbadmin_..."
                  aria-label="管理令牌"
                  onChange={(event) => setValue(event.target.value)}
                />
                <IconButton
                  icon={visible ? "eyeOff" : "eye"}
                  label={visible ? "隐藏令牌" : "显示令牌"}
                  onClick={() => setVisible((current) => !current)}
                  className="password-toggle"
                />
              </div>
            </Field>
            {error ? <ErrorBanner message={error} /> : null}
            <Button
              type="submit"
              variant="primary"
              size="lg"
              block
              loading={busy}
              iconRight="arrowRight"
            >
              {busy ? "正在验证…" : "进入控制台"}
            </Button>
          </form>

          <div className="login-help">
            <Icon name="info" size={16} />
            <p>
              令牌位于服务端 <code>data/admin_token.txt</code>，或由{" "}
              <code>WB_ADMIN_TOKEN</code> 环境变量指定。
            </p>
          </div>
        </div>

        <p className="login-footnote">
          <span className="status-dot is-online" />
          OpenAI 兼容 · Anthropic 兼容 · Responses API
        </p>
      </section>
    </div>
  );
}
