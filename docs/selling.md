# Sell on Good Turn

You run your store by talking to your own AI app. Good Turn shows your items to buyers and their AI apps. Buyers pay you directly, and Good Turn never holds your money.

## What you need

- A Google account, to sign in to Good Turn.
- An AI app that can connect to other services. This guide uses Claude. Connecting works on its Free plan too, which allows one connector of this kind.
- A Stripe, Wise Business or Monzo Business account in your own name or your business's name, with its identity check finished.

## 1. Connect your AI app

In Claude on the web:

1. Open **Customize**, then **Connectors**, and choose **Add custom connector**.
2. Enter Good Turn's seller address. It ends in `/seller/mcp`, and your store page on Good Turn shows it.
3. Choose **Add**, then connect. Sign in with Google and choose **Allow**.

In Claude Code, run this with Good Turn's address, then use `/mcp` to sign in:

```sh
claude mcp add --transport http good-turn-seller https://<good-turn-address>/seller/mcp
```

You can remove the app's access at any time on your store page, at `/seller`.

## 2. Add the selling skill

The skill tells your AI app how to write honest listings and check payments. Everything works without it, but the answers are better with it.

1. Download `selling-on-good-turn.zip` from your store page.
2. In Claude, turn on **Code execution and file creation** under **Settings**, **Capabilities**. Skills need it.
3. Open **Plugins**, choose **Add**, then **Upload plugin**, and pick the file. If you see **Customize** instead, open **Skills** there, choose **+**, **Create skill** and **Upload a skill**.

For Claude Code alone, unpack the file into `~/.claude/skills/`.

## 3. Open your store

Tell your AI app: "Open my store on Good Turn." It asks for a name, an email address for buyers and your returns terms. Good Turn then checks your store, and buyers can find it after that. You can prepare items while you wait.

## 4. List an item

1. Tell your AI app what you want to sell. It asks about the condition, faults, price, postage and where the item came from.
2. Make a payment link for the price and postage together. Use it for this item only.
   - **Stripe:** choose **Limit the number of payments** and set it to 1. Collect billing and shipping addresses, so you know where to post the item.
   - **Wise Business:** choose **Single use**. The link works for 30 days.
   - **Monzo Business:** share a payment link from the **Get Paid** tab. Choose a single-use link, not a reusable one.
3. Give the link to your AI app. It saves the link and gives you the address of the item's page.
4. On that page, add a photo and confirm the payment link. Open the link first and check the amount and the name.
5. Go back to your AI app, read the listing, and say yes to put it on sale.

A new price needs a new payment link, and you confirm that one in the same way.

## 5. When someone pays

Look in your own Stripe, Wise or Monzo account. Never rely on an email or a screenshot. When you can see the money, tell your AI app or mark the item as sold on its page. Then post it.

If no money comes, put the item back on sale the same way. A bank transfer can take up to 24 hours.

Refunds and returns are between you and the buyer, in your own payment account.

## If something looks wrong

Remove your AI app's access on your store page first. That works at once. Then contact Good Turn.
