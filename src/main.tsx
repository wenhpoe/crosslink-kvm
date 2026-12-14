import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { OverlayWindow } from "./windows/OverlayWindow";
import { VaultPopupWindow } from "./windows/VaultPopupWindow";
import { DesktopWindow } from "./windows/DesktopWindow";
import { PipWindow } from "./windows/PipWindow";
import { SidecarWindow } from "./windows/SidecarWindow";
import { SnipWindow } from "./windows/SnipWindow";
import { PinWindow } from "./windows/PinWindow";
import "./styles.css";

import { listenForFailures } from "./diagnostics";

listenForFailures();
const hash = window.location.hash;

const RootView: React.FC = () => {
  if (hash.startsWith("#overlay")) return <OverlayWindow />;
  if (hash.startsWith("#vault")) return <VaultPopupWindow />;
  if (hash === "#desktop" || hash.startsWith("#desktop?")) return <DesktopWindow />;
  if (hash.startsWith("#pip")) return <PipWindow />;
  if (hash.startsWith("#sidecar")) return <SidecarWindow />;
  if (hash.startsWith("#snip")) return <SnipWindow />;
  if (hash.startsWith("#pin")) return <PinWindow />;
  return (
    <ErrorBoundary scope="CONSOLE">
      <App />
    </ErrorBoundary>
  );
};

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <RootView />
  </React.StrictMode>
);
