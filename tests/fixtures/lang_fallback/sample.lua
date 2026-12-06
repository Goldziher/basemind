local function hello(name)
  return "hello " .. name
end

function Greeter(name)
  return hello(name)
end

print(Greeter("world"))
