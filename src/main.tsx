import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import { OverlayWindow } from "./windows/OverlayWindow";
import { VaultPopupWindow } from "./windows/VaultPopupWindow";
import { PipWindow } from "./windows/PipWindow";
import { SidecarWindow } from "./windows/SidecarWindow";
import "./styles.css";

const hash = window.location.hash;

const RootView: React.FC = () => {
  if (hash.startsWith("#overlay")) return <OverlayWindow />;
  if (hash.startsWith("#vault")) return <VaultPopupWindow />;
  if (hash.startsWith("#pip")) return <PipWindow />;
  if (hash.startsWith("#sidecar")) return <SidecarWindow />;
  return <App />;
};

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <RootView />
  </React.StrictMode>
);
