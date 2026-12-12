using System;

public class Box
{
    public void Open() { }
}

public class Pipe(Box inner)
{
    public void Run()
    {
        inner.Open();
//             ^ defined: 5
    }
}

public class App
{
    public App(Box ctor)
    {
        ctor.Open();
//           ^ defined: 5
    }

    public void Method(Box arg, int count)
    {
        arg.Open();
//          ^ defined: 5
        count.Open();
//            ^ defined:
        void Local(Box inner)
        {
            inner.Open();
//                ^ defined: 5
        }
        Action<Box> lambda = (Box item) => item.Open();
//                                              ^ defined: 5
        Action<Box> implicitly = item => item.Open();
//                                             ^ defined:
    }
}
