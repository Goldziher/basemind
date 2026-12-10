namespace Org.Atlas.Grid
{
    public class Cell { }
}

namespace Org.Atlas
{
    public class Table { }
}

class App
{
    Org.Atlas.Grid.Cell a;
//  ^ defined: 1, 6
//      ^ defined: 1, 6
//            ^ defined: 1
//                 ^ defined: 3
    Org.Atlas.Table b;
//  ^ defined: 1, 6
//      ^ defined: 1, 6
//            ^ defined: 8
    Atlas.Grid.Cell c;
//  ^ defined:
//        ^ defined:
//             ^ defined:
}
