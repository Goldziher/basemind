enum class Color { RED, GREEN }
interface Shape { fun area(): Int }
object Registry {
    val entries = 0
    fun count() = entries
//                ^ defined: 4
}
class Holder {
    val name = "x"
    fun rename(name: String) {
        this.name = name
//           ^ defined:
//                  ^ defined: 10
    }
    fun show() = name
//               ^ defined: 9
    companion object {
        val DEFAULT = 1
    }
    fun fallback() = DEFAULT
//                   ^ defined: 18
}
fun pick(c: Color) = when (val chosen = c) {
    Color.RED -> chosen
//               ^ defined: 23
    else -> Color.GREEN
}
typealias Names = List<String>
fun names(): Names = emptyList()
//           ^ defined: 28
fun later(): Int {
    val first = second
//              ^ defined: 34
    val second = 2
    return first + second
//         ^ defined: 32
//                 ^ defined: 34
}
