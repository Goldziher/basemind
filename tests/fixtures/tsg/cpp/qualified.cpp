enum class Mode { Fast, Slow };
enum Plain { Alpha, Beta };
int pick(Mode m) {
//       ^ defined: 1
  Mode a = Mode::Fast;
//^ defined: 1
//         ^ defined: 1
//               ^ defined: 1
  return Alpha + Fast + m;
//       ^ defined: 2
//               ^ defined:
//                      ^ defined: 3
}
namespace outer {
namespace inner {
int deep() { return 1; }
}
}
int call() {
  return outer::inner::deep();
//       ^ defined: 14
//              ^ defined: 15
//                     ^ defined: 16
}
int skipped() { return outer::deep() + inner::deep(); }
//                            ^ defined:
//                                            ^ defined:
