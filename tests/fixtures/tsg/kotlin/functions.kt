const val LIMIT = 10
fun top(first: Int, second: Int): Int {
    val sum = first + second
//            ^ defined: 2
//                    ^ defined: 2
    return sum + LIMIT
//         ^ defined: 3
//               ^ defined: 1
}
fun forward(): Int = later() + 1
//                   ^ defined: 12
fun later(): Int = LIMIT
//                 ^ defined: 1
fun shadows(sum: Int): Int {
    val inner = sum
//              ^ defined: 14
    val sum = inner + 1
//            ^ defined: 15
    return sum
//         ^ defined: 17
}
fun blocks(): Int {
    val outer = 1
    if (outer > 0) {
//      ^ defined: 23
        val outer = 2
        println(outer)
//              ^ defined: 26
    }
    return outer
//         ^ defined: 23
}
fun locals(): Int {
    fun double(n: Int): Int = n * 2
//                            ^ defined: 34
    return double(2)
//         ^ defined: 34
}
fun recursive(n: Int): Int = if (n == 0) 0 else recursive(n - 1)
//                               ^ defined: 39
//                                              ^ defined: 39
//                                                        ^ defined: 39
