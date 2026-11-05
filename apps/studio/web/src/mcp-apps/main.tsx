import { createRoot } from "react-dom/client";
import { bridge } from "./bridge";
import { View } from "./View";
import "./view.css";

document.body.dataset.status = "loading";
const root = document.getElementById("root");
if (root) createRoot(root).render(<View />);
requestAnimationFrame(() => bridge.reportFirstHeight());
void bridge.connect();
