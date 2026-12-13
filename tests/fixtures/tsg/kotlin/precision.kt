class Item(val id: Int)
val shadow = 1
fun named(shadow: Int) {
    call(shadow = shadow)
//       ^ defined:
//                ^ defined: 3
}
fun members(item: Item) {
    val id = 5
    println(item.id)
//          ^ defined: 8
//               ^ defined: 1
}
fun untyped() {
    val made = Item(1)
    println(made.id)
//          ^ defined: 15
//               ^ defined:
}
class Holder(val size: Int) {
    fun run() {
        listOf(1).forEach { println(this.size) }
//                                       ^ defined:
        println(this.size)
//                   ^ defined: 20
    }
}
val implicit = listOf(1).map { it + 1 }
//                             ^ defined:
fun pair(left: Int, right: Int) = left to right
//                                ^ defined: 30
//                                     ^ defined:
//                                        ^ defined: 30
fun extension(item: Item) {
    println(item.missing)
//               ^ defined:
}
