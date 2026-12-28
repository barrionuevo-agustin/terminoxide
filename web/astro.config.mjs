import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://barrionuevo-agustin.github.io",
  base: process.env.GITHUB_ACTIONS === "true" ? "/terminoxide" : "/",
  output: "static",
  vite: {
    optimizeDeps: { include: ["gsap"] },
  },
});
