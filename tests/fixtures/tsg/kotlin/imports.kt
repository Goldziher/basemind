package demo
import demo.util.Helper
import demo.util.Other as Alias
import demo.util.*
fun usage(h: Helper, a: Alias) {
//           ^ defined: 2
//                      ^ defined: 3
    h.run()
//  ^ defined: 5
//    ^ defined:
}
