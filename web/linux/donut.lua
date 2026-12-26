-- Writes the frames of bin/donut, after Andy Sloane's donut.c. The PC in the page would take
-- longer to work one out than to show it, so the image is built with all of them.
local scene = dofile(arg[1])
local W, H = scene.W, scene.H
local sin, cos, floor, pi = math.sin, math.cos, math.floor, math.pi
local GLAZE, DOUGH = { 125, 168, 211, 224 }, { 94, 130, 172, 222 }
local FRAMES, size = 180, 34

local function draw(n)
  local a, b = 4 * pi * n / FRAMES, 2 * pi * n / FRAMES
  local cA, sA, cB, sB = cos(a), sin(a), cos(b), sin(b)
  local z, colors_at = {}, {}
  for t = 0, 6.28, 0.04 do
    local ct, st = cos(t), sin(t)
    local cx = 2 + ct
    local colors = st > -0.2 + 0.25 * sin(t * 3) and GLAZE or DOUGH
    for p = 0, 6.28, 0.012 do
      local cp, sp = cos(p), sin(p)
      if cA * ct * sp + st * sA < 0.1 then -- it does not face away
        local x = cx * (cB * cp + sA * sB * sp) - st * cA * sB
        local y = cx * (sB * cp - sA * cB * sp) + st * cA * cB
        local iz = 1 / (5 + cA * cx * sp + st * sA)
        local at = floor(H - size * iz * y) * W + floor(W / 2 + size * iz * x)
        local light = cp * ct * sB - cA * ct * sp - sA * st + cB * (cA * st - ct * sA * sp)
        local color = colors[math.max(1, math.min(4, floor(light * 2 + 2)))]
        if iz > (z[at] or 0) then z[at], colors_at[at] = iz, color end
      end
    end
  end
  scene.clear()
  for at, color in pairs(colors_at) do scene.pixel(at % W, at // W, color) end
  return scene.changes()
end

local first = draw(0)
io.write("return { first = ", ("%q"):format(first), ",\n")
for n = 1, FRAMES do io.write(("%q"):format(draw(n)), ",\n") end
io.write("}\n")
