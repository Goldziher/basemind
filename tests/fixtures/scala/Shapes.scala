package geometry

import scala.math.Pi

trait Shape {
  def area: Double
}

abstract class Base(val id: Int)

class Circle(val radius: Double) extends Base(0) with Shape {
  def area: Double = Pi * radius * radius

  def scaled(factor: Double): Circle = new Circle(radius * factor)

  def apply(factor: Double): Circle = Circle(radius * factor)
}

class Arc(val radius: Double) extends geometry.Base(0) with Shape {
  def area: Double = Pi * radius * radius
}

object Helper {
  def make(radius: Double): Shape = new Circle(radius)

  def describe(shape: Shape): String = shape.area.toString()
}
