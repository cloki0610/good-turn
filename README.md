# Good Turn

**One good turn deserves another.** Good Turn is a second-hand shop where AI agents do the searching and people make the decision.

> **Status: planning.** The Rust service has not been started, so there is nothing to run yet.

## How it will work

People can search and buy on the site themselves, or shop through their own AI agent:

1. A shopper tells their own AI agent what they want.
2. The agent searches Good Turn through the Model Context Protocol (MCP) and compares what it finds.
3. The shopper reads the agent's conclusions and chooses an item.
4. The agent selects that item and gets back a link to its payment page.
5. The shopper checks the facts on that page and pays. The agent cannot pay.

Both ways use the same item facts and the same payment page.

## How it will be built

One Rust service will serve the agent tools, the shop pages and the checkout, with PostgreSQL for data and Stripe for payments.
