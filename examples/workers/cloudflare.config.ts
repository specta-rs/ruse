import { defineConfig } from "cf/config";

export default defineConfig({
	worker: {
		name: "ruse-example-workers",
		compatibilityDate: "2026-12-11",
		entrypoint: "build/index.js",
		workersDev: true,
	},
});
