using System;
using System.Collections.Generic;

namespace Geometry.Shapes
{
    public interface IShape
    {
        double Area();
    }

    public interface INamed : IShape
    {
        string Name { get; }
    }

    public abstract class Base
    {
        protected int id;
    }

    public class Circle : Base, IShape, IEquatable<Circle>
    {
        private readonly double radius;

        public Circle(double radius)
        {
            this.radius = radius;
        }

        public double Area()
        {
            return Helper.Pi() * radius * radius;
        }

        public bool Equals(Circle other) => other != null;
    }

    public struct Point : IShape
    {
        public double X { get; set; }

        public double Area() => 0;
    }

    public record Pair(int A, int B) : Base;

    public enum Color
    {
        Red,
        Green
    }

    public static class Helper
    {
        public static double Pi() => Math.Round(3.14159, 2);

        public static IShape Make()
        {
            var list = new List<int>();
            list.Add(1);
            return new Circle(1.0);
        }
    }
}
