open class Base {
    fun inherited() {}
}
class Account(val owner: String, balance: Int) : Base() {
//                                               ^ defined: 1
    var total = balance
//              ^ defined: 4
    fun deposit(amount: Int) {
        total += amount
//      ^ defined: 6
//               ^ defined: 8
        audit(owner)
//      ^ defined: 18
//            ^ defined: 4
        inherited()
//      ^ defined: 2
    }
    fun audit(who: String) = who
//                           ^ defined: 18
}
class Wallet(private val owner: Person, var cash: Int) {
    fun report(): String {
        return owner.name + this.cash
//             ^ defined: 21
//                   ^ defined: 35
//                               ^ defined: 21
    }
    fun transfer(target: Wallet) {
        target.cash = cash
//      ^ defined: 28
//             ^ defined: 21
//                    ^ defined: 21
    }
}
class Person(val name: String)
class Registry {
    companion object {
        const val MAX = 5
        fun create(): Registry = Registry()
//                               ^ defined: 36
    }
    fun limit(): Int = MAX
//                     ^ defined: 38
}
fun build() = Registry.create()
//            ^ defined: 36
//                     ^ defined: 39
object Config {
    val level = 3
}
fun read() = Config.level
//           ^ defined: 48
//                  ^ defined: 49
enum class Color { RED, GREEN }
fun pick() = Color.RED
//           ^ defined: 54
//                 ^ defined: 54
class Outer {
    class Nested(val id: Int)
    fun make(): Nested = Nested(1)
//              ^ defined: 59
//                       ^ defined: 59
}
fun chain(w: Wallet): String = w.owner.name
//                             ^ defined: 64
//                               ^ defined: 21
//                                     ^ defined: 35
