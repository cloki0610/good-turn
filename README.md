# Good Turn

**One good turn deserves another.** Good Turn is a second-hand shop where AI agents do the searching and people make the decision.

> **Not ready for real payments.** The current website can record an order without confirming the payment. Use Stripe test keys only.

## How it will work

1. A shopper tells their own AI agent what they want.
2. The agent searches Good Turn through the Model Context Protocol (MCP) and compares what it finds.
3. The shopper reads the agent's conclusions and chooses an item.
4. The agent selects that item and gets back a link to its payment page.
5. The shopper checks the facts on that page and pays. The agent cannot pay.

## What is here

| Folder | What it is | Status |
| --- | --- | --- |
| [django](django) | The current website, with the Good Turn brand and content | Runs locally, not for real sales |
| `rust` | The new service: agent tools, shop pages and checkout | Not started |

The Django site is the reference for pages and wording until the Rust service replaces it.
