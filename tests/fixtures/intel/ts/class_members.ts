// Golden edges, and a known gap: oxc_semantic is single-file, so a member access has no edge.
class Counter {
  count = 0;
  bump(): number {
    return this.count + 1;
//              ^ defined:
  }
}
const instance = new Counter();
//                   ^ defined: 2
void instance.bump();
//   ^ defined: 9
//            ^ defined:
