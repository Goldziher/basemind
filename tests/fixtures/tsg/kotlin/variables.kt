fun loops(items: List<Int>, pairs: List<Pair<Int, Int>>) {
    for (item in items) {
//               ^ defined: 1
        println(item)
//              ^ defined: 2
    }
    for ((key, value) in pairs) {
//                       ^ defined: 1
        println(key + value)
//              ^ defined: 7
//                    ^ defined: 7
    }
}
fun after(items: List<Int>): Int {
    for (item in items) {
        println(item)
    }
    return item
//         ^ defined:
}
fun guarded(): Int {
    try {
        run()
    } catch (failure: Exception) {
        println(failure)
//              ^ defined: 24
    }
    return failure
//         ^ defined:
}
fun describe(x: Int): String {
    return when (val y = x + 1) {
//                       ^ defined: 31
        1 -> "one $y"
//                 ^ defined: 32
        else -> y.toString()
//              ^ defined: 32
    }
}
fun lambdas(base: Int) {
    val add = { extra: Int, more -> base + extra + more }
//                                  ^ defined: 40
//                                         ^ defined: 41
//                                                 ^ defined: 41
    add(1, 2)
//  ^ defined: 41
}
fun destructure(pair: Pair<Int, Int>): Int {
    val (left, right) = pair
//                      ^ defined: 48
    return left + right
//         ^ defined: 49
//                ^ defined: 49
}
fun order(): Int {
    val early = ahead
//              ^ defined:
    val ahead = 1
    return early + ahead
//                 ^ defined: 58
}
val dup = 1
fun selfInit(): Int {
    val dup = dup + 1
//            ^ defined: 62
    return dup
//         ^ defined: 64
}
