import { useEffect, useMemo, useState } from "react";
import { api, formatWindow } from "../api";
import { Icon } from "../components/Icon";
import {
  Badge,
  Button,
  CopyButton,
  EmptyState,
  ErrorBanner,
  PageHeader,
  SearchInput,
  Segmented,
  Skeleton,
  useToast,
} from "../components/ui";
import type { ModelInfo } from "../types";

type CapabilityFilter = "all" | "tools" | "reasoning" | "images";

function cleanTag(tag: string) {
  return tag
    .replace(/^badge:/, "")
    .replace(/#[0-9a-f]{3,8}\b/gi, "")
    .replace(/[:：]\s*$/, "")
    .trim();
}

function readableCatalogError(message: string) {
  if (/<html|<!doctype/i.test(message)) {
    const title =
      message.match(/<title[^>]*>([^<]*)<\/title>/i)?.[1]?.trim() ||
      message.match(/<h1[^>]*>([^<]*)<\/h1>/i)?.[1]?.trim();
    return title
      ? `模型目录刷新失败：上游返回「${title}」`
      : "模型目录刷新失败：上游返回了无法解析的错误响应。";
  }
  const compact = message.replace(/\s+/g, " ").trim();
  return compact.length > 320 ? `${compact.slice(0, 320)}…` : compact;
}

export default function Models() {
  const toast = useToast();
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [query, setQuery] = useState("");
  const [capability, setCapability] = useState<CapabilityFilter>("all");

  const load = async (refresh = false) => {
    if (refresh) setRefreshing(true);
    try {
      const result = await api<{ models: ModelInfo[]; error: string | null }>(
        `/admin/api/models${refresh ? "?refresh=1" : ""}`
      );
      setModels(result.models);
      const nextError = result.error ? readableCatalogError(result.error) : "";
      setError(nextError);
      if (refresh) {
        if (result.error) toast.error(nextError);
        else toast.success(`已从上游刷新 ${result.models.length} 个模型`);
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "加载模型目录失败");
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  };

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const counts = useMemo(
    () => ({
      all: models.length,
      tools: models.filter((model) => model.supports_tools).length,
      reasoning: models.filter((model) => model.supports_reasoning).length,
      images: models.filter((model) => model.supports_images).length,
    }),
    [models]
  );

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return models.filter((model) => {
      if (capability === "tools" && !model.supports_tools) return false;
      if (capability === "reasoning" && !model.supports_reasoning) return false;
      if (capability === "images" && !model.supports_images) return false;
      if (!needle) return true;
      return [
        model.id,
        model.name || "",
        model.description_zh || "",
        model.description_en || "",
      ].some((value) => value.toLowerCase().includes(needle));
    });
  }, [models, capability, query]);

  return (
    <>
      <PageHeader
        eyebrow="Model catalog"
        title="模型目录"
        description="浏览上游可用模型及其上下文、输出与能力标记。"
        actions={
          <Button
            variant="secondary"
            icon="refresh"
            loading={refreshing}
            onClick={() => load(true)}
          >
            {refreshing ? "刷新中…" : "刷新目录"}
          </Button>
        }
      />

      <section className="catalog-strip">
        <div className="catalog-strip-main">
          <span className="catalog-live">
            <span className="status-dot is-online" />
            上游目录
          </span>
          <strong>{loading ? "同步中…" : `${models.length} 个模型可用`}</strong>
          <span>来自 WorkBuddy 的模型目录，调用时直接把 model 字段设置为模型 ID。</span>
        </div>
        <div className="catalog-strip-tags">
          <span>
            <Icon name="plug" size={14} />
            工具 {counts.tools}
          </span>
          <span>
            <Icon name="sparkles" size={14} />
            推理 {counts.reasoning}
          </span>
          <span>
            <Icon name="eye" size={14} />
            视觉 {counts.images}
          </span>
        </div>
      </section>

      <div className="list-toolbar">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索模型名称、ID 或描述…"
          label="搜索模型"
        />
        <Segmented
          items={[
            { value: "all", label: "全部", count: counts.all },
            { value: "tools", label: "工具", count: counts.tools },
            { value: "reasoning", label: "推理", count: counts.reasoning },
            { value: "images", label: "视觉", count: counts.images },
          ]}
          value={capability}
          onChange={setCapability}
          label="按能力筛选模型"
        />
        <span className="toolbar-count">
          显示 {filtered.length} / {models.length}
        </span>
      </div>

      {error ? <ErrorBanner message={error} /> : null}

      {loading ? (
        <div className="model-grid">
          {Array.from({ length: 6 }).map((_, index) => (
            <div className="card model-card" key={index}>
              <Skeleton lines={4} />
            </div>
          ))}
        </div>
      ) : models.length === 0 ? (
        <div className="card">
          <EmptyState
            icon="models"
            title="模型目录为空"
            description="还没有从上游获取到模型。确认账号可用后，点击右上角刷新目录。"
            action={
              <Button icon="refresh" loading={refreshing} onClick={() => load(true)}>
                重新获取
              </Button>
            }
          />
        </div>
      ) : filtered.length === 0 ? (
        <div className="card">
          <EmptyState
            compact
            icon="search"
            title="没有匹配的模型"
            description="尝试清空搜索词或切换能力筛选。"
            action={
              <Button
                size="sm"
                onClick={() => {
                  setQuery("");
                  setCapability("all");
                }}
              >
                清空筛选
              </Button>
            }
          />
        </div>
      ) : (
        <div className="model-grid">
          {filtered.map((model) => {
            const description = model.description_zh || model.description_en;
            const tags = (model.tags || []).map(cleanTag).filter(Boolean);
            return (
              <article className="model-card" key={model.id}>
                <header className="model-card-head">
                  <span className="model-mark">
                    <Icon name="models" size={20} />
                  </span>
                  <div className="model-title">
                    <h3>{model.name || model.id}</h3>
                    <code>{model.id}</code>
                  </div>
                  <CopyButton text={model.id} label="复制模型 ID" compact />
                </header>

                {description ? (
                  <p className="model-desc">{description}</p>
                ) : (
                  <p className="model-desc is-muted">该模型暂未提供描述。</p>
                )}

                <div className="model-specs">
                  <div>
                    <small>上下文窗口</small>
                    <strong>{formatWindow(model.context_window)}</strong>
                  </div>
                  <div>
                    <small>最大输出</small>
                    <strong>{formatWindow(model.max_output_tokens)}</strong>
                  </div>
                </div>

                <footer className="model-card-foot">
                  <div className="model-tags">
                    {model.supports_tools ? <Badge tone="blue">工具</Badge> : null}
                    {model.supports_reasoning ? <Badge tone="violet">推理</Badge> : null}
                    {model.supports_images ? <Badge tone="green">视觉</Badge> : null}
                    {tags.slice(0, 2).map((tag) => (
                      <Badge key={tag} tone="neutral">
                        {tag}
                      </Badge>
                    ))}
                  </div>
                  <a className="model-try" href="#/playground" aria-label={`在调试台使用 ${model.id}`}>
                    调试
                    <Icon name="arrowUpRight" size={14} />
                  </a>
                </footer>
              </article>
            );
          })}
        </div>
      )}
    </>
  );
}
