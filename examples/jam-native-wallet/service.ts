import { action, wallet, stateMap, record, address, u64, query } from "jam";

// Test faucet. Each signer can issue to itself. Not a scarce asset.
const Account = record({ balance: u64, changes: u64 });
const accounts = stateMap({ schema: "accounts/v1", key: address, value: Account });

export const issue = action({
  auth: wallet(),
  input: { from: address, amount: u64 },
  execute(ctx, input) {
    const old = accounts.get(input.from) ?? { balance: 0n, changes: 0n };
    accounts.set(input.from, {
      balance: old.balance + input.amount,
      changes: old.changes + 1n,
    });
  },
});

export const transfer = action({
  auth: wallet(),
  input: { from: address, to: address, amount: u64 },
  execute(ctx, input) {
    if (input.from !== input.to && input.amount > 0n) {
      const sender = accounts.get(input.from) ?? { balance: 0n, changes: 0n };
      const recipient = accounts.get(input.to) ?? { balance: 0n, changes: 0n };
      if (sender.balance >= input.amount) {
        accounts.set(input.from, {
          balance: sender.balance - input.amount,
          changes: sender.changes + 1n,
        });
        accounts.set(input.to, {
          balance: recipient.balance + input.amount,
          changes: recipient.changes + 1n,
        });
      }
    }
  },
});

export const getAccount = query(accounts);
