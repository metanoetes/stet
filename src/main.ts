import { createStet } from "./ui";
import "./style.css";

const root = document.getElementById("app");
if (!root) throw new Error("#app root missing from index.html");
createStet(root);
