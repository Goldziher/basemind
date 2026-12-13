// Golden edges: function declarations are hoisted, `var` is function scoped, a use before a
// `let`/`const` still binds to it, and an inner declaration below a use wins over an outer one.
const early = hoisted();
//            ^ defined: 5
function hoisted() {
  return 1;
}
function varHoist() {
  const before = later;
//               ^ defined: 12
  if (before) {
    var later = 2;
  }
  return later;
//       ^ defined: 12
}
function readsLater() {
  return laterConst;
//       ^ defined: 21
}
const laterConst = 1;
const readsTdz = tdz + 1;
//               ^ defined: 24
let tdz = 2;
const shadowed = 1;
function tdzShadow() {
  const read = shadowed;
//             ^ defined: 29
  const shadowed = 2;
  return read;
}
