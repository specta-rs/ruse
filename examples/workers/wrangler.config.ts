import { defineWranglerConfig } from "wrangler/experimental-config";

// Build settings for the cf Wrangler bundler: worker-build compiles the crate
// and writes build/index.js, which the Worker entrypoint points at.
export default defineWranglerConfig({
	build: {
		command: 'cargo install -q "worker-build@^0.9" && worker-build --release',
	},
});
