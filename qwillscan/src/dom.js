// Tiny helpers for building elements. No framework: pages build their DOM
// once, then update the parts that change.

const SVG = "http://www.w3.org/2000/svg";

function build(el, attrs, kids) {
  for (const [key, value] of Object.entries(attrs || {})) {
    if (value === undefined || value === null || value === false) continue;
    if (key === "class") el.setAttribute("class", value);
    else if (key === "text") el.textContent = value;
    else if (key === "on") for (const [type, fn] of Object.entries(value)) el.addEventListener(type, fn);
    else if (key === "vars") for (const [name, v] of Object.entries(value)) el.style.setProperty(name, v);
    else el.setAttribute(key, value === true ? "" : value);
  }
  add(el, kids);
  return el;
}

function add(el, kids) {
  for (const kid of kids.flat(Infinity)) {
    if (kid === null || kid === undefined || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
}

/** h("button", { class: "btn", on: { click } }, "Send") */
export function h(tag, attrs, ...kids) {
  return build(document.createElement(tag), attrs, kids);
}

/** Same, for SVG elements. */
export function svg(tag, attrs, ...kids) {
  return build(document.createElementNS(SVG, tag), attrs, kids);
}

/** Replaces everything inside `el`. */
export function fill(el, ...kids) {
  el.replaceChildren();
  add(el, kids);
  return el;
}

export const $ = (selector, root = document) => root.querySelector(selector);
