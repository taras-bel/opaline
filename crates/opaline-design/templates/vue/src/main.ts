/* Entry point. Order matters: the token contract loads before any
   component style, the studio hook installs before the app paints. */
import { createApp } from "vue";
import { createRouter, createWebHistory } from "vue-router";
import App from "./App.vue";
import "./tokens.css";
import "./app.css";
import { installStudioHook } from "./lib/studio";
import Home from "./pages/Home.vue";
import About from "./pages/About.vue";

installStudioHook("{{SYSTEM_ID}}");

createApp(App).use(
  createRouter({
    history: createWebHistory(),
    routes: [
      { path: "/", component: Home },
      { path: "/about", component: About },
    ],
  }),
).mount("#root");
