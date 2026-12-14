// Starter spaces for the editor. Each one is small, works as it is, and
// shows one thing the SDK (spaces-sdk.js, `window.qwill`) can do.

const BASE_CSS = `:root { color-scheme: light; }
body { font: 16px/1.55 system-ui, sans-serif; background: #fbf7ef; color: #2a2118; margin: 0; }
main { max-width: 34rem; margin: 2.5rem auto; padding: 0 1.25rem; }
h1 { font: 600 2rem/1.15 Georgia, serif; margin: 0 0 .75rem; }
button { font: inherit; padding: .55rem 1rem; border-radius: 999px; border: 1px solid #2a2118; background: #2a2118; color: #fbf7ef; cursor: pointer; }
input, textarea { font: inherit; padding: .55rem .7rem; border: 1px solid #c9bda6; border-radius: 8px; width: 100%; box-sizing: border-box; background: #fff; }
.muted { color: #7a6b57; }
`;

export const TEMPLATES = [
  {
    id: "hello",
    label: "Hello, chain",
    note: "reads the chain live, saves a note",
    name: "My first space",
    html: `<main>
  <h1>Hello from the chain</h1>
  <p>This page is stored on Qwill. It reads the chain while you look at it.</p>
  <p class="big">Slot <span id="slot">…</span></p>
  <p>Blocks take <span id="speed">…</span> on this node.</p>
  <form id="note">
    <label for="text">Leave a note (saved on your own shelf, up to 64 bytes)</label>
    <input id="text" maxlength="64">
    <button>Save</button>
  </form>
  <p id="yours" class="muted"></p>
</main>`,
    js: `qwill.onSlot(async (chain) => {
  document.getElementById("slot").textContent = chain.slot;
  const { stats } = await qwill.head();
  document.getElementById("speed").textContent = (stats.observed_slot_ms / 1000).toFixed(2) + " s";
});

async function showNote() {
  const me = await qwill.account().catch(() => null);
  if (!me) return;
  const note = await qwill.kv.get("note", me.address);
  document.getElementById("yours").textContent = note ? "Your note: " + note : "";
}
showNote();

document.getElementById("note").addEventListener("submit", async (event) => {
  event.preventDefault();
  try {
    await qwill.kv.set("note", document.getElementById("text").value);
    document.getElementById("yours").textContent = "Saved. It lands in the next block.";
  } catch (error) {
    document.getElementById("yours").textContent = error.message;
  }
});`,
    css: `${BASE_CSS}.big { font-size: 2rem; }
form { display: grid; gap: .5rem; margin-top: 2rem; }`,
  },
  {
    id: "tip-jar",
    label: "Tip jar",
    note: "takes payments and checks them on chain",
    name: "Tip jar",
    html: `<main>
  <h1>Leave a tip</h1>
  <p class="muted">Every tip goes straight to this space's owner, signed in your own wallet.</p>
  <div class="amounts">
    <button data-amount="0.5">0.5 QWL</button>
    <button data-amount="1">1 QWL</button>
    <button data-amount="5">5 QWL</button>
  </div>
  <p id="status" class="muted"></p>
  <h2>Recent payments in</h2>
  <ol id="tips"></ol>
</main>`,
    js: `let owner = null;

async function start() {
  const { space } = await qwill.info();
  owner = space.owner.address;
  showTips();
}

// The owner's history, filtered to coins that came in (tips, and anything
// else sent to the owner: the chain cannot tell a tip from a payment).
// For tips only, keep a list on your own shelf or in a contract.
async function showTips() {
  const { txs } = await qwill.txs({ address: owner, limit: 20 });
  const tips = txs.filter((tx) => tx.kind === "transfer" && tx.to && tx.to.address === owner && tx.coin === "QWL");
  document.getElementById("tips").innerHTML = tips.length
    ? tips.map((tx) => "<li>" + (Number(tx.amount) / 1e6) + " QWL from " + (tx.from.handle ? "@" + tx.from.handle : tx.from.address.slice(0, 10) + "…") + "</li>").join("")
    : "<li class='muted'>Nothing yet. Be the first.</li>";
}

for (const button of document.querySelectorAll("[data-amount]")) {
  button.addEventListener("click", async () => {
    const status = document.getElementById("status");
    try {
      const { id } = await qwill.pay({ to: owner, amount: button.dataset.amount, memo: "a tip" });
      status.textContent = "Thank you! Waiting for the next block…";
      const stop = qwill.onSlot(async () => {
        try {
          const { tx } = await qwill.tx(id);
          status.textContent = tx.status === "ok" ? "Your tip landed. Thank you." : "The tip did not go through: " + tx.reason;
          stop();
          showTips();
        } catch {
          // not in a block yet
        }
      });
    } catch (error) {
      status.textContent = error.message;
    }
  });
}

start();`,
    css: `${BASE_CSS}.amounts { display: flex; gap: .5rem; flex-wrap: wrap; margin: 1.5rem 0; }
h2 { font: 600 1.2rem Georgia, serif; margin-top: 2rem; }
li { margin: .3rem 0; }`,
  },
  {
    id: "guestbook",
    label: "Guestbook",
    note: "shows Streams posts and who visited",
    name: "Guestbook",
    html: `<main>
  <h1>The qwill's guestbook</h1>
  <p class="muted">Sign it with a word (saved on your shelf), and see what people are saying on Streams.</p>
  <form id="sign">
    <input id="word" maxlength="64" placeholder="Your word for the book">
    <button>Sign</button>
  </form>
  <p id="you" class="muted"></p>
  <h2>Latest on Streams</h2>
  <ul id="posts"></ul>
</main>`,
    js: `async function showPosts() {
  const { posts } = await qwill.streams.feed({ limit: 8 });
  const list = document.getElementById("posts");
  list.replaceChildren(...posts.map((post) => {
    const item = document.createElement("li");
    const who = post.handle ? "@" + post.handle : post.author.address.slice(0, 10) + "…";
    item.textContent = who + ": " + post.text;
    return item;
  }));
}

document.getElementById("sign").addEventListener("submit", async (event) => {
  event.preventDefault();
  const you = document.getElementById("you");
  try {
    await qwill.kv.set("signed", document.getElementById("word").value);
    you.textContent = "Signed. Your word lands in the next block.";
  } catch (error) {
    you.textContent = error.message;
  }
});

qwill.onSlot(showPosts);`,
    css: `${BASE_CSS}form { display: flex; gap: .5rem; }
h2 { font: 600 1.2rem Georgia, serif; margin-top: 2rem; }
li { margin: .4rem 0; }`,
  },
];

export const SDK_HELP = [
  ["qwill.info() / qwill.head()", "this space and the chain head; the slot and block speed"],
  ["qwill.onSlot(fn)", "call fn on every new slot; returns a stop function"],
  ["qwill.blocks(), .block(n), .txs({ address }), .tx(id), .address(who), .holders()", "the explorer's lookups"],
  ["qwill.streams.feed(), .profile('@name'), .post(id), .name('sky')", "Streams: posts, profiles, names"],
  ["qwill.account()", "who is visiting ({ address }), if they chose to say"],
  ["qwill.kv.get(key, who) / qwill.kv.set(key, value)", "small values on each visitor's own shelf (set asks them)"],
  ["qwill.pay({ to, amount, coin, memo })", "ask the visitor to pay; returns { id } to check with qwill.tx(id)"],
  ["qwill.contract.read(input) / .call(input)", "this space's contract: read for free, or run it as the visitor (asks them)"],
  ["qwill.hex.from(text) / .text(hex) / .bytes(hex)", "helpers for contract input and output"],
];
