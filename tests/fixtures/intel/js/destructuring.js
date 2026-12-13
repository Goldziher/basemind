// Golden edges: destructuring declares each binding once; property keys and rest sources are not uses.
const source = { a: 1, b: 2, c: 3 };
const { a, b: renamed, ...others } = source;
//         ^ defined:
//                                   ^ defined: 2
const sum = a + renamed + others.c;
//          ^ defined: 3
//              ^ defined: 3
//                        ^ defined: 3
//                               ^ defined:
const [first, , third = first] = [1, 2, 3];
//                      ^ defined: 11
const total = first + third;
//            ^ defined: 11
//                    ^ defined: 11
function pick({ left, right: [inner] }, rest = left) {
//                                             ^ defined: 16
  return [left, inner, rest, missing];
//        ^ defined: 16
//              ^ defined: 16
//                     ^ defined: 16
//                           ^ defined:
}
