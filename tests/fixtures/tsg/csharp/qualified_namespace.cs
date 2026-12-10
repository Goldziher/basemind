namespace Geo.Maps;

public class Pin { }

class App
{
    Geo.Maps.Pin a;
//  ^ defined: 1
//      ^ defined: 1
//           ^ defined: 3
    Pin b;
//  ^ defined: 3
    Geo.Maps.Missing c;
//  ^ defined: 1
//      ^ defined: 1
//           ^ defined:
    Maps.Pin d;
//  ^ defined:
//       ^ defined:
}
