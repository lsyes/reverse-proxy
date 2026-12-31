import { useCallback, useEffect, useState } from "react";
import QRCode from "qrcode";
import { api, post } from "../api";
import { Icon } from "./Icon";
import { Button, ErrorBanner, Modal, Segmented } from "./ui";

type LoginTab = "qr" | "sms";

interface LoginAccount {
  name: string;
}

export function LoginDialog({
  open,
  onClose,
  onDone,
}: {
  open: boolean;
  onClose: () => void;
  onDone: (account: LoginAccount) => void;
}) {
  const [tab, setTab] = useState<LoginTab>("qr");

  const [qrState, setQrState] = useState("");
  const [authUrl, setAuthUrl] = useState("");
  const [qrImage, setQrImage] = useState("");
  const [qrBusy, setQrBusy] = useState(false);
  const [qrError, setQrError] = useState("");
  const [qrExpired, setQrExpired] = useState(false);

  const [smsSession, setSmsSession] = useState("");
  const [phone, setPhone] = useState("");
  const [code, setCode] = useState("");
  const [sending, setSending] = useState(false);
  const [verifying, setVerifying] = useState(false);
  const [countdown, setCountdown] = useState(0);
  const [smsNote, setSmsNote] = useState("");
  const [smsError, setSmsError] = useState("");

  const startQr = useCallback(async () => {
    setQrBusy(true);
    setQrError("");
    setQrExpired(false);
    setQrImage("");
    setQrState("");
    setAuthUrl("");
    try {
      const result = await post<{ state: string; auth_url: string }>(
        "/admin/api/login/handoff/start"
      );
      const image = await QRCode.toDataURL(result.auth_url, {
        width: 260,
        margin: 1,
        errorCorrectionLevel: "M",
      });
      setQrState(result.state);
      setAuthUrl(result.auth_url);
      setQrImage(image);
    } catch (cause) {
      setQrError(cause instanceof Error ? cause.message : "生成登录二维码失败");
    } finally {
      setQrBusy(false);
    }
  }, []);

  // Reset and start a fresh login flow whenever the dialog opens.
  useEffect(() => {
    if (!open) return;
    setTab("qr");
    setSmsSession("");
    setPhone("");
    setCode("");
    setCountdown(0);
    setSmsNote("");
    setSmsError("");
    void startQr();
  }, [open, startQr]);

  // Poll the handoff state while the QR tab is active.
  useEffect(() => {
    if (!open || tab !== "qr" || !qrState) return;
    let cancelled = false;
    let timer = 0;
    const deadline = Date.now() + 5 * 60 * 1000;
    const tick = async () => {
      if (Date.now() > deadline) {
        setQrExpired(true);
        setQrError("二维码已过期，请点击「刷新二维码」重新获取。");
        return;
      }
      try {
        const result = await api<{ status: string; account?: LoginAccount }>(
          `/admin/api/login/handoff/poll?state=${encodeURIComponent(qrState)}`
        );
        if (cancelled) return;
        if (result.status === "done" && result.account) {
          onDone(result.account);
          return;
        }
        timer = window.setTimeout(tick, 2000);
      } catch (cause) {
        if (cancelled) return;
        setQrExpired(true);
        setQrError(cause instanceof Error ? cause.message : "查询登录状态失败");
      }
    };
    timer = window.setTimeout(tick, 1500);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [open, tab, qrState, onDone]);

  useEffect(() => {
    if (!open || countdown <= 0) return;
    const timer = window.setTimeout(() => {
      setCountdown((value) => Math.max(0, value - 1));
    }, 1000);
    return () => window.clearTimeout(timer);
  }, [open, countdown]);

  const ensureSmsSession = async () => {
    if (smsSession) return smsSession;
    const result = await post<{ session_state: string }>("/admin/api/login/sms/start");
    setSmsSession(result.session_state);
    return result.session_state;
  };

  const sendCode = async () => {
    if (!phone.trim() || sending || countdown > 0) return;
    setSending(true);
    setSmsError("");
    setSmsNote("");
    try {
      const session = await ensureSmsSession();
      const result = await post<{
        status: string;
        retry_after?: number | null;
      }>("/admin/api/login/sms/send", {
        session_state: session,
        phone: phone.trim(),
      });
      if (result.status === "captcha_required") {
        setSmsError("当前需要图形安全验证，请改用「二维码登录」，或在浏览器中打开官方登录页完成登录。");
        return;
      }
      setCountdown(result.retry_after ?? 60);
      setSmsNote(
        result.status === "cooldown"
          ? "发送过于频繁，请等待倒计时结束后重试。"
          : "验证码已发送，请查看手机短信。"
      );
    } catch (cause) {
      setSmsSession("");
      setSmsError(cause instanceof Error ? cause.message : "发送验证码失败");
    } finally {
      setSending(false);
    }
  };

  const verifyCode = async () => {
    if (!phone.trim() || !code.trim() || verifying) return;
    setVerifying(true);
    setSmsError("");
    try {
      const session = await ensureSmsSession();
      const result = await post<{ status: string; account?: LoginAccount }>(
        "/admin/api/login/sms/verify",
        {
          session_state: session,
          phone: phone.trim(),
          code: code.trim(),
        }
      );
      if (result.status === "done" && result.account) {
        onDone(result.account);
      }
    } catch (cause) {
      setSmsSession("");
      setSmsError(cause instanceof Error ? cause.message : "登录失败");
    } finally {
      setVerifying(false);
    }
  };

  const qrReady = !qrBusy && !qrError && Boolean(qrImage);

  return (
    <Modal
      open={open}
      onClose={onClose}
      title="登录 WorkBuddy 账号"
      description="无需 WorkBuddy 桌面端：扫码打开官方登录页，或直接用手机验证码登录。"
      size="md"
      footer={
        <Button onClick={onClose} disabled={sending || verifying}>
          关闭
        </Button>
      }
    >
      <div className="login-modal-tabs">
        <Segmented<LoginTab>
          items={[
            { value: "qr", label: "二维码登录" },
            { value: "sms", label: "短信验证码" },
          ]}
          value={tab}
          onChange={(value) => {
            setTab(value);
            setSmsError("");
            if (value === "qr" && !qrState && !qrBusy) void startQr();
          }}
          label="登录方式"
        />
      </div>

      {tab === "qr" ? (
        <div className="login-panel">
          {qrReady ? (
            <div className="login-qr">
              <img src={qrImage} alt="WorkBuddy 登录二维码" />
              <p className="login-qr-hint">
                用手机扫描二维码打开 WorkBuddy 登录页，在手机上完成登录（支持微信扫码或短信验证码）。
                登录完成后会自动添加账号。
              </p>
              <div className="login-qr-actions">
                {authUrl ? (
                  <a
                    className="btn btn-ghost btn-sm"
                    href={authUrl}
                    target="_blank"
                    rel="noreferrer"
                  >
                    <Icon name="external" size={15} />
                    在浏览器中打开
                  </a>
                ) : null}
                <Button
                  size="sm"
                  variant="ghost"
                  icon="refresh"
                  loading={qrBusy}
                  onClick={startQr}
                >
                  刷新二维码
                </Button>
              </div>
              {qrExpired ? (
                <p className="login-note">二维码已过期，请点击「刷新二维码」重新获取。</p>
              ) : null}
            </div>
          ) : qrBusy ? (
            <div className="login-panel-loading">
              <span className="spinner" aria-hidden="true" />
              <span>正在生成登录二维码…</span>
            </div>
          ) : null}

          {qrError ? <ErrorBanner message={qrError} /> : null}

          {!qrReady && !qrBusy && !qrError ? (
            <div className="login-qr-actions">
              <Button variant="primary" icon="refresh" onClick={startQr}>
                重新生成二维码
              </Button>
            </div>
          ) : null}
        </div>
      ) : (
        <div className="login-panel">
          <div className="field">
            <span className="field-label">手机号</span>
            <input
              value={phone}
              placeholder="请输入手机号"
              inputMode="tel"
              autoComplete="tel"
              data-autofocus
              onChange={(event) => setPhone(event.target.value)}
            />
            <span className="field-hint">
              中国大陆手机号可直接填写 11 位；其他国家或地区请带 + 区号。
            </span>
          </div>

          <div className="field">
            <span className="field-label">验证码</span>
            <div className="login-sms-row">
              <input
                value={code}
                placeholder="6 位验证码"
                inputMode="numeric"
                autoComplete="one-time-code"
                maxLength={6}
                onChange={(event) => setCode(event.target.value.replace(/\D/g, ""))}
              />
              <Button
                variant="secondary"
                loading={sending}
                disabled={!phone.trim() || countdown > 0}
                onClick={sendCode}
              >
                {countdown > 0 ? `${countdown}s 后重发` : "获取验证码"}
              </Button>
            </div>
            {smsNote ? <span className="field-hint">{smsNote}</span> : null}
          </div>

          {smsError ? <ErrorBanner message={smsError} /> : null}

          <div className="login-sms-submit">
            <Button
              variant="primary"
              icon="user"
              loading={verifying}
              disabled={!phone.trim() || !code.trim()}
              onClick={verifyCode}
            >
              登录并添加账号
            </Button>
          </div>
          <p className="login-note">
            验证码会由 WorkBuddy 官方登录服务发送。登录成功后，访问令牌与刷新令牌会直接保存到代理的账号池。
          </p>
        </div>
      )}
    </Modal>
  );
}
