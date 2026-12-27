/* Entry point. Order matters: the token contract loads before any
   component style, the studio hook installs before the app paints. */
import { render } from "solid-js/web";
import { Route, Router } from "@solidjs/router";
import "./tokens.css";
import "./app.css";
import { installStudioHook } from "./lib/studio";
import Home from "./pages/Home";
import About from "./pages/About";

installStudioHook("{{SYSTEM_ID}}");

render(
  () => (
    <Router>
      <Route path="/" component={Home} />
      <Route path="/about" component={About} />
    </Router>
  ),
  document.getElementById("root")!,
);
