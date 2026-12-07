namespace Geo;

public class Circle { }

public enum Color { Red }

class App
{
    Geo.Circle a;
//  ^ defined: 1
//      ^ defined: 3
    Circle b;
//  ^ defined: 3
    Geo.Color c;
//  ^ defined: 1
//      ^ defined: 5
    void M() { var x = Geo.Color.Red; }
//                     ^ defined: 1
//                         ^ defined: 5
//                               ^ defined: 5
    void N() { var y = Geo.Circle; }
//                         ^ defined: 3
    Geo.Missing d;
//  ^ defined: 1
//      ^ defined:
    Other.Circle e;
//  ^ defined:
//        ^ defined:
}
