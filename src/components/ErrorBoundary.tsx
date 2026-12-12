import React from "react";
import { report } from "../diagnostics";

interface Props {
  children: React.ReactNode;
  scope?: string;
  resetKey?: string | number;
}

interface State {
  hasError: boolean;
  errorMessage: string;
}

export class ErrorBoundary extends React.Component<Props, State> {
  constructor(props: Props) {
    super(props);
    this.state = { hasError: false, errorMessage: "" };
  }

  static getDerivedStateFromError(error: unknown): State {
    const msg = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    return { hasError: true, errorMessage: msg };
  }

  componentDidUpdate(prevProps: Props) {
    if (this.state.hasError && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ hasError: false, errorMessage: "" });
    }
  }

  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    report("render_error", { error });
    console.error(`[CrossLink ErrorBoundary:${this.props.scope ?? "root"}]`, error, info);
  }

  render() {
    if (this.state.hasError) {
      return (
        <div
          className="ceramic-panel"
          style={{
            margin: "24px auto",
            maxWidth: 560,
            display: "flex",
            flexDirection: "column",
            gap: 12,
          }}
        >
          <div>
            <div className="panel-eyebrow">RENDER RECOVERY // {this.props.scope ?? "VIEW"}</div>
            <h2 className="panel-title">界面渲染出现异常，已自动隔离保护</h2>
            <p className="panel-desc">
              核心键鼠共享与后台服务不受影响，可点击下方按钮立即恢复本页视图。
            </p>
          </div>
          <div className="oled-log" style={{ maxHeight: 110 }}>
            {this.state.errorMessage || "未知渲染异常"}
          </div>
          <div style={{ display: "flex", gap: 8, justifyContent: "flex-end" }}>
            <button
              className="key-btn key-btn-orange key-btn-sm"
              onClick={() => this.setState({ hasError: false, errorMessage: "" })}
            >
              重新渲染页面
            </button>
          </div>
        </div>
      );
    }

    return this.props.children;
  }
}
