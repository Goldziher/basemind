template <typename T>
inline T twice(T value) {
//     ^ defined: 1
//             ^ defined: 1
  T copy = value;
//^ defined: 1
//         ^ defined: 2
  return copy;
//       ^ defined: 5
}
template <typename T>
struct Box {
  T held;
//^ defined: 11
  T get() const { return held; }
//^ defined: 11
//                       ^ defined: 13
};
int use() {
  Box<int> b;
//^ defined: 12
  return b.held + twice(2);
//       ^ defined: 20
//         ^ defined: 13
//                ^ defined: 2
}
