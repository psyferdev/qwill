// Small SVG charts, no library: one measure per chart (small multiples, so no
// legend; the title names it), a hover layer with a crosshair and tooltip, and
// a table view of the same numbers for anyone who can't use the picture.

import { h, svg } from "./dom.js";

const W = 640;
const H = 200;
const PAD = { top: 12, right: 12, bottom: 26, left: 52 };

/** 0, then a "nice" top: 1, 2 or 5 times a power of ten, at or above `max`. */
function niceTop(max) {
  if (!(max > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(max));
  for (const m of [1, 2, 5, 10]) if (m * p >= max) return m * p;
  return 10 * p;
}

function short(v) {
  const a = Math.abs(v);
  if (a >= 1e9) return `${+(v / 1e9).toFixed(1)}B`;
  if (a >= 1e6) return `${+(v / 1e6).toFixed(1)}M`;
  if (a >= 1e4) return `${+(v / 1e3).toFixed(1)}k`;
  return Number.isInteger(v) ? v.toLocaleString("en-US") : `${+v.toFixed(2)}`;
}

/**
 * One chart.
 * - `points`: [{ start_ms, ... }], oldest first.
 * - `value(p)`: the number to plot.
 * - `format(v)`: the number as people read it (tooltip, headline, table).
 * - `kind`: "bar" for counts per bucket, "line" for a level (supply, a rate).
 * - `label(ms)`: a bucket's start as text, for the axis and tooltip.
 * - `headline`: "latest" (the last bucket) or "total" (the sum).
 */
export function chart({ title, points, value, format, kind = "bar", label, headline = "total", note, floor }) {
  const values = points.map(value);
  const top = niceTop(Math.max(...values, floor ?? 0));
  const iw = W - PAD.left - PAD.right;
  const ih = H - PAD.top - PAD.bottom;
  const step = iw / Math.max(1, points.length);
  const x = (i) => PAD.left + step * i + step / 2;
  const y = (v) => PAD.top + ih - (v / top) * ih;

  const grid = [0, 0.5, 1].map((f) =>
    svg(
      "g",
      { class: "chart-grid" },
      svg("line", { x1: PAD.left, x2: W - PAD.right, y1: y(top * f), y2: y(top * f) }),
      svg("text", { x: PAD.left - 8, y: y(top * f) + 4, "text-anchor": "end" }, short(top * f)),
    ),
  );
  const ticks = [0, Math.floor((points.length - 1) / 2), points.length - 1]
    .filter((i, n, all) => i >= 0 && all.indexOf(i) === n)
    .map((i) => svg("text", { class: "chart-tick", x: x(i), y: H - 8, "text-anchor": i === 0 ? "start" : i === points.length - 1 ? "end" : "middle" }, label(points[i].start_ms)));

  let marks;
  if (kind === "line") {
    const d = values.map((v, i) => `${i ? "L" : "M"}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join("");
    const area = `${d}L${x(values.length - 1).toFixed(1)},${y(0)}L${x(0).toFixed(1)},${y(0)}Z`;
    marks = [svg("path", { class: "chart-area", d: area }), svg("path", { class: "chart-line", d })];
  } else {
    // Thin bars with a 2px gap; rounded only at the data end, anchored on the baseline.
    const bw = Math.max(1, Math.min(18, step - 2));
    marks = values.map((v, i) => {
      if (!v) return null;
      const hgt = Math.max(1, y(0) - y(v));
      const r = Math.min(4, bw / 2, hgt);
      const x0 = x(i) - bw / 2;
      const y0 = y(0) - hgt;
      const d = `M${x0},${y(0)}V${y0 + r}Q${x0},${y0} ${x0 + r},${y0}H${x0 + bw - r}Q${x0 + bw},${y0} ${x0 + bw},${y0 + r}V${y(0)}Z`;
      return svg("path", { class: "chart-bar", d });
    });
  }

  const cross = svg("line", { class: "chart-cross", y1: PAD.top, y2: PAD.top + ih, visibility: "hidden" });
  const dot = svg("circle", { class: "chart-dot", r: 4, visibility: "hidden" });
  const tip = h("div", { class: "chart-tip", hidden: true, role: "status" });
  const hover = points.map((p, i) =>
    svg("rect", {
      class: "chart-hit",
      x: PAD.left + step * i,
      y: PAD.top,
      width: step,
      height: ih,
      on: {
        mouseenter() {
          cross.setAttribute("x1", x(i));
          cross.setAttribute("x2", x(i));
          cross.setAttribute("visibility", "visible");
          if (kind === "line") {
            dot.setAttribute("cx", x(i));
            dot.setAttribute("cy", y(values[i]));
            dot.setAttribute("visibility", "visible");
          }
          tip.textContent = "";
          tip.append(h("strong", {}, format(values[i])), h("span", {}, label(p.start_ms, true)));
          tip.hidden = false;
          // Keep it inside the plot: anchored on its left or right edge near the sides.
          const at = (x(i) / W) * 100;
          tip.style.left = `${at}%`;
          tip.style.transform = at > 70 ? "translateX(-100%) translateX(-8px)" : at < 30 ? "translateX(8px)" : "translateX(-50%)";
        },
        mouseleave() {
          cross.setAttribute("visibility", "hidden");
          dot.setAttribute("visibility", "hidden");
          tip.hidden = true;
        },
      },
    }),
  );

  const picture = svg(
    "svg",
    { viewBox: `0 0 ${W} ${H}`, class: "chart-svg", role: "img", "aria-label": `${title}: ${points.length} points, latest ${format(values.at(-1) ?? 0)}` },
    grid,
    svg("line", { class: "chart-base", x1: PAD.left, x2: W - PAD.right, y1: y(0), y2: y(0) }),
    marks,
    cross,
    dot,
    ticks,
    hover,
  );

  const total = values.reduce((a, b) => a + b, 0);
  const shown = headline === "latest" ? values.at(-1) ?? 0 : total;
  const tableView = h(
    "details",
    { class: "chart-table" },
    h("summary", {}, "Table"),
    h(
      "div",
      { class: "table-wrap" },
      h(
        "table",
        {},
        h("thead", {}, h("tr", {}, h("th", { scope: "col" }, "From"), h("th", { scope: "col" }, title))),
        h("tbody", {}, points.map((p, i) => h("tr", {}, h("td", {}, label(p.start_ms, true)), h("td", { class: "num" }, format(values[i]))))),
      ),
    ),
  );

  return h(
    "figure",
    { class: "chart" },
    h(
      "figcaption",
      {},
      h("span", { class: "chart-title" }, title),
      h("span", { class: "chart-head num" }, format(shown), h("small", { class: "muted" }, headline === "latest" ? " now" : " in all")),
    ),
    h("div", { class: "chart-plot" }, picture, tip),
    note ? h("p", { class: "chart-note muted" }, note) : null,
    tableView,
  );
}
