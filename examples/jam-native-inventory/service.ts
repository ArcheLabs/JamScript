import { action, publicAction, state, u64 } from "jam";

const stock = state({ schema: "stock/v1", value: u64 });
const sales = state({ schema: "sales/v1", value: u64 });

export const receive = action({
  auth: publicAction(),
  input: { boxes: u64, units: u64 },
  execute(ctx, input) {
    stock.set((stock.get() ?? 0n) + input.boxes * input.units);
  },
});

export const sell = action({
  auth: publicAction(),
  input: { amount: u64 },
  execute(ctx, input) {
    sales.set((sales.get() ?? 0n) + input.amount);
    stock.set((stock.get() ?? 0n) - input.amount);
  },
});
