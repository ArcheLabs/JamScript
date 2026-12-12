import { action, publicAction, state, u64, bool } from "jam";

const used = state({ schema: "used/v1", value: u64 });
const denied = state({ schema: "denied/v1", value: bool });

export const reserve = action({
  auth: publicAction(),
  input: { enabled: bool, amount: u64 },
  execute(ctx, input) {
    const current = used.get() ?? 0n;
    const allowed = input.enabled && input.amount > 0n && input.amount <= 10n - current;
    if (allowed) {
      used.set(current + input.amount);
      denied.set(false);
    } else {
      denied.set(true);
    }
  },
});
