import { connectGuide, connectSkillPath } from "./agent-setup.mjs";

/** Serves /skill.md in dev and emits it with the build, so Studio's static file serving returns it as text/markdown. */
export const connectSkillPlugin = () => ({
  name: "connect-skill",
  configureServer(server) {
    server.middlewares.use(connectSkillPath, (_request, response) => {
      response.setHeader("Content-Type", "text/markdown; charset=utf-8");
      response.end(connectGuide());
    });
  },
  generateBundle() { this.emitFile({ type: "asset", fileName: connectSkillPath.slice(1), source: connectGuide() }); },
});
