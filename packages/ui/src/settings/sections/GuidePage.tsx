import { useLayoutEffect, useRef, useState } from "react";
import ArrowBackOutlinedIcon from "@mui/icons-material/ArrowBackOutlined";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";
import CheckCircleRoundedIcon from "@mui/icons-material/CheckCircleRounded";
import CheckOutlinedIcon from "@mui/icons-material/CheckOutlined";
import OpenInNewOutlinedIcon from "@mui/icons-material/OpenInNewOutlined";
import logoUrl from "../../../../../assets/logoWithoutBg.svg?no-inline";
import { CalligraphyPhrase } from "../components/CalligraphyPhrase";
import { hasTauri, invokeSettings } from "../../ipc";
import type { GuideExternalLink } from "../../types";
import { FileImportSection } from "../components/FileImportSection";
import { useSettings } from "../store";
import { useDictionaryImport, useOctagramImport } from "../useResourceImport";

type GuideStep = "welcome" | "dictionary" | "octagram" | "done";
type TransitionDirection = "initial" | "forward" | "backward";

const GUIDE_STEPS: Array<{ id: GuideStep; label: string }> = [
  { id: "welcome", label: "欢迎" },
  { id: "dictionary", label: "词库" },
  { id: "octagram", label: "模型" },
  { id: "done", label: "完成" },
];

const DICTIONARY_SOURCES: Array<{
  link: GuideExternalLink;
  name: string;
  hint: string;
}> = [
  {
    link: "rime_ice",
    name: "雾凇拼音（rime-ice）",
    hint: "默认全拼 · 解压选 cn_dicts/*.dict.yaml",
  },
  {
    link: "rime_wanxiang",
    name: "万象拼音（rime-wanxiang）",
    hint: "选纯全拼版 · 解压选 dicts/*.dict.yaml",
  },
];

export function GuidePage() {
  const { settings, blocking, update, restartEngine, showToast, setActiveSection } = useSettings();
  const busy = blocking !== null;
  const [navState, setNavState] = useState<{ step: GuideStep; dir: TransitionDirection }>({
    step: "welcome",
    dir: "initial",
  });
  const { step, dir } = navState;
  const stepperRef = useRef<HTMLElement>(null);
  const tabRefs = useRef<Partial<Record<GuideStep, HTMLButtonElement | null>>>({});
  const [indicator, setIndicator] = useState<{
    left: number;
    width: number;
    ready: boolean;
    animated: boolean;
  }>({ left: 0, width: 0, ready: false, animated: false });
  const { accept: dictionaryAccept, chooseDictionary, handlePreviewDictionary } = useDictionaryImport(update, showToast);
  const { accept: octagramAccept, chooseOctagram, handlePreviewOctagram } = useOctagramImport(update, showToast, {
    successMessage: hasTauri ? undefined : "Octagram 模型已导入（浏览器预览仅模拟状态）",
    onImported: hasTauri ? restartEngine : undefined,
  });

  const dictionaries = settings.dictionaries;
  const totalRows = dictionaries.reduce((sum, item) => sum + (item.rows ?? 0), 0);
  const hasZeroRowDictionary = dictionaries.some((item) => item.rows === 0);
  const hasUsableDictionary = dictionaries.length > 0 && totalRows > 0;
  const octagramModel = settings.octagram_model;
  const stepIndex = GUIDE_STEPS.findIndex((item) => item.id === step);

  useLayoutEffect(() => {
    const updateIndicator = (animate: boolean) => {
      const el = tabRefs.current[step];
      if (!el || el.offsetWidth <= 0) return;
      setIndicator((prev) => ({
        left: el.offsetLeft,
        width: el.offsetWidth,
        ready: true,
        animated: animate && prev.ready,
      }));
    };
    updateIndicator(true);
    const onResize = () => updateIndicator(false);
    window.addEventListener("resize", onResize);
    const observer =
      typeof ResizeObserver !== "undefined" && stepperRef.current
        ? new ResizeObserver(() => updateIndicator(false))
        : null;
    if (observer && stepperRef.current) observer.observe(stepperRef.current);
    return () => {
      window.removeEventListener("resize", onResize);
      observer?.disconnect();
    };
  }, [step]);

  const goToStep = (next: GuideStep) => {
    setNavState((prev) => {
      if (prev.step === next) return prev;
      const prevIdx = GUIDE_STEPS.findIndex((item) => item.id === prev.step);
      const nextIdx = GUIDE_STEPS.findIndex((item) => item.id === next);
      return { step: next, dir: nextIdx >= prevIdx ? "forward" : "backward" };
    });
  };

  const openGuideLink = async (link: GuideExternalLink) => {
    await invokeSettings("settings_open_guide_link", { link }, (message) => showToast(message, "error"));
  };

  return (
    <div className="guide-shell" aria-busy={busy} inert={busy}>
      <header className="guide-topbar">
        <div className="guide-brand">
          <img className="guide-brand-logo" src={logoUrl} alt="Yivacy IME" />
        </div>
        <nav ref={stepperRef} className="guide-stepper" aria-label="引导进度">
          {GUIDE_STEPS.map((item, index) => {
            const isCurrent = item.id === step;
            const isDone =
              index < stepIndex ||
              (item.id === "dictionary" && hasUsableDictionary) ||
              (item.id === "octagram" && octagramModel?.enabled === true);
            return (
              <button
                key={item.id}
                ref={(node) => {
                  tabRefs.current[item.id] = node;
                }}
                type="button"
                className={`guide-step-tab ${isCurrent ? `is-current${indicator.ready ? "" : " is-fallback"}` : ""} ${isDone ? "is-done" : ""}`}
                aria-current={isCurrent ? "step" : undefined}
                disabled={busy}
                onClick={() => goToStep(item.id)}
              >
                <span>{item.label}</span>
              </button>
            );
          })}
          {indicator.ready ? (
            <span
              aria-hidden="true"
              className={`guide-step-indicator ${indicator.animated ? "is-animated" : ""}`}
              style={{ width: `${indicator.width}px`, transform: `translate3d(${indicator.left}px, 0, 0)` }}
            />
          ) : null}
        </nav>
        <button
          type="button"
          className="text-button guide-skip-button"
          disabled={busy}
          onClick={() => setActiveSection("overview")}
        >
          跳过引导
        </button>
      </header>

      <main className="guide-stage">
        <div className={`guide-canvas is-${dir}`} key={step}>
          {step === "welcome" ? (
            <section className="guide-welcome" aria-label="欢迎使用 Yivacy IME">
              <h1 className="guide-sr-only">欢迎使用 Yivacy IME</h1>
              <CalligraphyPhrase />
              <footer className="guide-nav-bar">
                <button
                  type="button"
                  className="text-button"
                  disabled={busy}
                  onClick={() => setActiveSection("overview")}
                >
                  直接进入设置
                </button>
                <button
                  type="button"
                  className="primary-button guide-cta"
                  disabled={busy}
                  onClick={() => goToStep("dictionary")}
                >
                  <span>开始配置</span>
                  <ArrowForwardOutlinedIcon fontSize="small" />
                </button>
              </footer>
            </section>
          ) : null}

          {step === "dictionary" ? (
            <section className="guide-step-view" aria-label="第一步：导入纯全拼词库">
              <header className="guide-step-header">
                <span className="guide-kicker">STEP 01 · 必需</span>
                <h1>导入纯全拼词库</h1>
                <p>仅支持纯全拼 .dict.yaml，请勿选含 ; 辅助码或只含 import_tables 的索引总表。</p>
              </header>

              <div className={`guide-action-card ${hasUsableDictionary ? "is-selected" : ""}`}>
                <div className="guide-action-copy">
                  <div className="guide-action-title">
                    <strong>
                      {hasUsableDictionary
                        ? `已导入 ${dictionaries.length} 个词库（共 ${totalRows.toLocaleString()} 条）`
                        : "选择本地 .dict.yaml 词库文件"}
                    </strong>
                    {hasUsableDictionary ? <CheckCircleRoundedIcon className="guide-selected-icon" /> : null}
                  </div>
                </div>
                <FileImportSection
                  label={dictionaries.length > 0 ? "继续添加" : "选择词库文件"}
                  inputId="guide-dictionary-file-input"
                  accept={dictionaryAccept}
                  multiple
                  disabled={busy}
                  onChoose={() => void chooseDictionary()}
                  onPreviewFileSelected={handlePreviewDictionary}
                />
              </div>

              {dictionaries.length > 0 ? (
                <div className="guide-files-status">
                  <div className="guide-chip-row">
                    {dictionaries.map((item) => (
                      <span className={`guide-file-chip ${item.rows === 0 ? "is-warn" : ""}`} key={item.file}>
                        {item.file} · {item.rows === null ? "尚未生成" : `${item.rows.toLocaleString()} 条`}
                      </span>
                    ))}
                  </div>
                  {hasZeroRowDictionary ? (
                    <p className="guide-inline-warning" role="status">
                      检测到 0 词条文件：如为 import_tables 索引总表或含辅助码文件，请改选子目录分表。
                    </p>
                  ) : null}
                </div>
              ) : null}

              <div className="guide-resource-section">
                <span className="guide-resource-label">还没有词库？前往获取纯全拼词典</span>
                <div className="guide-source-grid">
                  {DICTIONARY_SOURCES.map((source) => (
                    <div className="guide-source-card" key={source.link}>
                      <div className="guide-source-copy">
                        <strong>{source.name}</strong>
                        <span>{source.hint}</span>
                      </div>
                      <button
                        type="button"
                        className="text-button guide-source-link"
                        disabled={busy}
                        onClick={() => void openGuideLink(source.link)}
                      >
                        <span>下载</span>
                        <OpenInNewOutlinedIcon fontSize="inherit" />
                      </button>
                    </div>
                  ))}
                </div>
              </div>

              <footer className="guide-nav-bar">
                <button
                  type="button"
                  className="guide-secondary-btn"
                  disabled={busy}
                  onClick={() => goToStep("welcome")}
                >
                  <ArrowBackOutlinedIcon fontSize="small" />
                  <span>上一步</span>
                </button>
                <button
                  type="button"
                  className={hasUsableDictionary ? "primary-button guide-cta" : "guide-secondary-btn"}
                  disabled={busy}
                  onClick={() => goToStep("octagram")}
                >
                  <span>{hasUsableDictionary ? "下一步" : "跳过此步"}</span>
                  <ArrowForwardOutlinedIcon fontSize="small" />
                </button>
              </footer>
            </section>
          ) : null}

          {step === "octagram" ? (
            <section className="guide-step-view" aria-label="第二步：安装 Octagram 搭配模型">
              <header className="guide-step-header">
                <span className="guide-kicker">STEP 02 · 可选</span>
                <h1>安装 Octagram 搭配模型</h1>
                <p>这是可选步骤，当前默认的 YivacyIME-LM 已有较好的效果。根据上下文词语搭配重排候选，提升长句准确率；导入后引擎自动重启生效。</p>
              </header>

              <div className={`guide-action-card ${octagramModel?.enabled ? "is-selected" : ""}`}>
                <div className="guide-action-copy">
                  <div className="guide-action-title">
                    <strong>{octagramModel?.enabled ? `已启用「${octagramModel.name}」` : "选择本地 .gram 搭配模型"}</strong>
                    {octagramModel?.enabled ? <CheckCircleRoundedIcon className="guide-selected-icon" /> : null}
                  </div>
                </div>
                <FileImportSection
                  label={octagramModel ? "更换模型" : "选择模型文件"}
                  inputId="guide-octagram-file-input"
                  accept={octagramAccept}
                  disabled={busy}
                  onChoose={() => void chooseOctagram()}
                  onPreviewFileSelected={handlePreviewOctagram}
                />
              </div>

              <div className="guide-resource-section">
                <span className="guide-resource-label">模型下载来源</span>
                <div className="guide-source-card">
                  <div className="guide-source-copy">
                    <strong>万象语法模型（rime-wanxiang-data）</strong>
                    <span>前往仓库下载适配的 .gram 语法模型</span>
                  </div>
                  <button
                    type="button"
                    className="text-button guide-source-link"
                    disabled={busy}
                    onClick={() => void openGuideLink("rime_wanxiang_data")}
                  >
                    <span>下载</span>
                    <OpenInNewOutlinedIcon fontSize="inherit" />
                  </button>
                </div>
              </div>

              <footer className="guide-nav-bar">
                <button
                  type="button"
                  className="guide-secondary-btn"
                  disabled={busy}
                  onClick={() => goToStep("dictionary")}
                >
                  <ArrowBackOutlinedIcon fontSize="small" />
                  <span>上一步</span>
                </button>
                <button
                  type="button"
                  className={octagramModel?.enabled ? "primary-button guide-cta" : "guide-secondary-btn"}
                  disabled={busy}
                  onClick={() => goToStep("done")}
                >
                  <span>{octagramModel?.enabled ? "下一步" : "跳过此步"}</span>
                  <ArrowForwardOutlinedIcon fontSize="small" />
                </button>
              </footer>
            </section>
          ) : null}

          {step === "done" ? (
            <section className="guide-step-view" aria-label="完成：配置就绪">
              <header className="guide-step-header">
                <span className="guide-kicker">STEP 03 · 完成</span>
                <h1>配置完成，欢迎使用字在</h1>
                <p>现在可以在任意应用中切换 Yivacy 中文输入法畅快输入，或进入设置微调体验。</p>
              </header>

              <div className="guide-summary-cards">
                <div className={`guide-summary-card ${hasUsableDictionary ? "is-selected" : ""}`}>
                  <div className="guide-action-title">
                    <strong>全拼词库</strong>
                    {hasUsableDictionary ? <CheckCircleRoundedIcon className="guide-selected-icon" /> : null}
                  </div>
                  <span>
                    {hasUsableDictionary
                      ? `已就绪 · ${dictionaries.length} 个词库（${totalRows.toLocaleString()} 条）`
                      : "尚未导入（可在设置中随时添加）"}
                  </span>
                </div>
                <div className={`guide-summary-card ${octagramModel?.enabled ? "is-selected" : ""}`}>
                  <div className="guide-action-title">
                    <strong>Octagram 搭配模型</strong>
                    {octagramModel?.enabled ? <CheckCircleRoundedIcon className="guide-selected-icon" /> : null}
                  </div>
                  <span>{octagramModel?.enabled ? `已启用 · ${octagramModel.name}` : "未启用（可选配置）"}</span>
                </div>
              </div>

              <footer className="guide-nav-bar">
                <button
                  type="button"
                  className="guide-secondary-btn"
                  disabled={busy}
                  onClick={() => goToStep("octagram")}
                >
                  <ArrowBackOutlinedIcon fontSize="small" />
                  <span>上一步</span>
                </button>
                <button
                  type="button"
                  className="primary-button guide-cta"
                  disabled={busy}
                  onClick={() => setActiveSection("overview")}
                >
                  <span>完成设置</span>
                  <CheckOutlinedIcon fontSize="small" />
                </button>
              </footer>
            </section>
          ) : null}
        </div>
      </main>
    </div>
  );
}
