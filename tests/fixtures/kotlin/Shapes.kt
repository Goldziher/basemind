package geometry

import kotlin.math.PI

interface Shape {
    fun area(): Double
}

abstract class Base(val id: Int)

class Circle(val radius: Double) : Base(0), Shape {
    override fun area(): Double = PI * radius * radius

    fun scaled(factor: Double): Circle = Circle(radius * factor)
}

class Delegating(private val shape: Shape) : Shape by shape

object Helper {
    fun make(radius: Double): Shape = Circle(radius)

    fun describe(shape: Shape): String = shape.area().toString()
}

fun main() {
    val circle = Circle(2.0)
    println(circle.area())
}
