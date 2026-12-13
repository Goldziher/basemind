// Golden edges: an inner binding hides the outer one, scope by scope.
const value = 1;
function viaParameter(value) {
  return value + 1;
//       ^ defined: 3
}
function viaBlock() {
  const value = 2;
  {
    const value = 3;
    var seen = value;
//             ^ defined: 10
  }
  return value;
//       ^ defined: 8
}
const items = [1];
const mapped = items.map((items) => items * 2);
//             ^ defined: 17
//                                  ^ defined: 18
function counter() {
  let count = 0;
  return () => {
    const count = 10;
    return count;
//         ^ defined: 24
  };
}
const top = value;
//          ^ defined: 2
try {
  top();
} catch (value) {
  console.log(value);
//            ^ defined: 33
}
