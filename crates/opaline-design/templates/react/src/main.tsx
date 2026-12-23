/* Entry point. Order matters: the token contract loads before any
   component style, the studio hook installs before the app paints. */
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter, Route, Routes } from "react-router-dom";
import "./tokens.css";
import "./app.css";
import { installStudioHook } from "./lib/studio";
import Home from "./pages/Home";
import About from "./pages/About";

installStudioHook("{{SYSTEM_ID}}");

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <BrowserRouter>
      <Routes>
        <Route path="/" element={<Home />} />
        <Route path="/about" element={<About />} />
      </Routes>
    </BrowserRouter>
  </StrictMode>,
);
