using Geo.Maps;
//    ^ defined: 5, 10
//        ^ defined: 5

namespace Geo.Maps
{
    public class Pin { }
}

namespace Geo.Roads
{
    public class Lane { }
}

class App
{
    Pin a;
//  ^ defined: 7
    Geo.Maps.Pin b;
//  ^ defined: 5, 10
//      ^ defined: 5
//           ^ defined: 7
    Geo.Roads.Lane c;
//  ^ defined: 5, 10
//      ^ defined: 10
//            ^ defined: 12
    Geo.Roads.Pin d;
//  ^ defined: 5, 10
//      ^ defined: 10
//            ^ defined:
}
