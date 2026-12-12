package demo
import demo.util.Helper
import demo.util.Other as Alias
const val LIMIT = 10
fun top(first: Int, second: Int): Int {
    val sum = first + second
//            ^ defined: 5
//                    ^ defined: 5
    return sum + LIMIT
//         ^ defined: 6
//               ^ defined: 4
}
class Account(val owner: String, balance: Int) {
    var total = balance
//              ^ defined: 13
    fun deposit(amount: Int) {
        total += amount
//      ^ defined: 14
//               ^ defined: 16
        audit(owner)
//      ^ defined: 24
//            ^ defined: 13
    }
    fun audit(who: String) = who
//                           ^ defined: 24
}
fun loops(items: List<Int>) {
    for (item in items) {
//               ^ defined: 27
        println(item)
//              ^ defined: 28
    }
    for ((key, value) in pairs) {
        println(key + value)
//              ^ defined: 33
//                    ^ defined: 33
    }
    try {
        run()
    } catch (failure: Exception) {
        println(failure)
//              ^ defined: 40
    }
}
fun lambdas(base: Int) {
    val add = { extra: Int, more -> base + extra + more }
//                                  ^ defined: 45
//                                         ^ defined: 46
//                                                 ^ defined: 46
    add(1, 2)
//  ^ defined: 46
    fun local(n: Int) = n
//                      ^ defined: 52
    local(1)
//  ^ defined: 52
}
fun usage(h: Helper, a: Alias) {
//           ^ defined: 2
//                      ^ defined: 3
}
