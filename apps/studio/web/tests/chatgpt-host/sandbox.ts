/**
 * Outer sandbox proxy on its own origin, per the MCP Apps "Sandbox proxy" section and
 * ext-apps/examples/basic-host. The harness serves this document with a CSP header built
 * from the resource's _meta.ui.csp; the view document written into the inner frame inherits it.
 */
declare const __HARNESS_ORIGINS__: { host: string };

if (window.self === window.top) throw new Error("sandbox.html must run inside the host iframe");

const hostOrigin = __HARNESS_ORIGINS__.host;
const ownOrigin = window.location.origin;

const inner = document.createElement("iframe");
inner.setAttribute("sandbox", "allow-scripts allow-same-origin allow-forms");
document.body.appendChild(inner);

window.addEventListener("message", (event) => {
  if (event.source === window.parent) {
    if (event.origin !== hostOrigin) return;
    if (event.data?.method === "ui/notifications/sandbox-resource-ready") {
      const { html } = event.data.params as { html: string };
      const doc = inner.contentDocument;
      if (!doc) throw new Error("Inner frame document unavailable");
      doc.open();
      doc.write(html);
      doc.close();
      return;
    }
    inner.contentWindow?.postMessage(event.data, "*");
    return;
  }
  if (event.source === inner.contentWindow) {
    if (event.origin !== ownOrigin) return;
    window.parent.postMessage(event.data, hostOrigin);
  }
});

window.parent.postMessage({ jsonrpc: "2.0", method: "ui/notifications/sandbox-proxy-ready", params: {} }, hostOrigin);
