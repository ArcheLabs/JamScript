import { action, publicAction, state, u64 } from "jam";

const count = state({ schema: "counter/v1", value: u64 });

export const increment = action({
  auth: publicAction(),
  input: { delta: u64 },
  execute(ctx, input) {
    count.set((count.get() ?? 0n) + input.delta);
  },
});
