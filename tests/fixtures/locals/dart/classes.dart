class Account {
  final String owner;
  int balance = 0;
  Account(this.owner, int start) : balance = start;
//                                 ^ defined: 3
//                                           ^ defined: 4
  void deposit(int amount) {
    balance += amount;
//  ^ defined: 3
//             ^ defined: 7
    audit(owner);
//  ^ defined: 15
//        ^ defined: 2
  }
  void audit(String who) {
    print(who);
//        ^ defined: 15
  }
  int get doubled => balance * 2;
//                   ^ defined: 3
  void rename(String owner) {
    print(owner);
//        ^ defined: 21
    other.owner = owner;
//                ^ defined: 21
  }
  void abstractOne(int missing);
  void usesMissing() { print(missing); }
//                           ^ defined:
}
enum Color { red, green }
Color pick() => Color.red;
//              ^ defined: 31
int later() {
  var first = second;
//            ^ defined: 37
  var second = 2;
  return first + second;
//       ^ defined: 35
//               ^ defined: 37
}
void named() {
  Account.build(owner: 1);
}
