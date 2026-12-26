-- For the programs that draw the whole screen of a PicoCalc, 80 by 39, about ten times a second.
-- It takes about 10 KB of output a second, so only the cells that change are sent.
local scene = { W = 80, H = 39 }
local W, H = scene.W, scene.H

-- A cell is a style and a character, or two colors of the 256 as one number: the upper and the
-- lower half of the cell, which are square pixels. 0 stands for no color.
local cells, shown = {}, {}

function scene.put(x, y, sgr, char) -- from 0
  if x >= 0 and x < W and y >= 0 and y < H then cells[y * W + x] = sgr .. "m" .. char end
end
function scene.text(x, y, sgr, s)
  for i = 1, #s do scene.put(x + i - 1, y, sgr, s:sub(i, i)) end
end
function scene.wide(x, y, sgr, char) -- a character of two cells
  if x + 1 < W and y >= 0 and y < H then scene.put(x, y, sgr, char); cells[y * W + x + 1] = "" end
end
function scene.pixel(x, y, color)
  if x < 0 or x >= W or y < 0 or y >= H * 2 then return end
  local at = y // 2 * W + x
  local cell = cells[at] or 0
  if type(cell) == "string" then return end -- text stays in front
  if y % 2 == 0 then cells[at] = color * 256 + cell % 256 else cells[at] = cell // 256 * 256 + color end
end
function scene.sprite(x, y, rows, colors)
  for j, row in ipairs(rows) do
    for i = 1, #row do
      local color = colors[row:sub(i, i)]
      if color then scene.pixel(x + i - 1, y + j - 1, color) end
    end
  end
end

function scene.clear() cells = {} end

-- What turns the screen from the last flush into the cells of now.
function scene.changes()
  local out, at, sgr, fg, bg = {}, -1, nil, nil, nil
  local function add(s) out[#out + 1] = s end
  local function colors(f, b)
    local codes = {}
    if sgr ~= "" then codes[1], sgr, fg, bg = "0", "", 0, 0 end
    if f and f ~= fg then codes[#codes + 1], fg = "38;5;" .. f, f end
    if b and b ~= bg then codes[#codes + 1], bg = b == 0 and "49" or "48;5;" .. b, b end
    if codes[1] then add("\27[" .. table.concat(codes, ";") .. "m") end
  end
  for i = 0, W * H - 1 do
    local cell = cells[i] or 0
    if cell ~= (shown[i] or 0) then
      shown[i] = cell
      if cell ~= "" then
        if at ~= i then
          if at > 0 and at // W == i // W then add("\27[" .. i - at .. "C")
          else add("\27[" .. i // W + 1 .. ";" .. i % W + 1 .. "H") end
        end
        if type(cell) == "string" then
          local style, char = cell:match("^([%d;]*)m(.*)$")
          if style ~= sgr then sgr = style; add("\27[0;" .. style .. "m") end
          add(char)
        else
          local top, bottom = cell // 256, cell % 256
          if top == bottom then
            if top ~= 0 and top == fg and top ~= bg then colors(top); add("█") else colors(nil, top); add(" ") end
          elseif bottom == 0 or top ~= 0 and (top == fg or bottom == bg) then colors(top, bottom); add("▀")
          else colors(bottom, top); add("▄") end
        end
        at = i + (cells[i + 1] == "" and 2 or 1)
        if at % W == 0 then at = -1 end
      end
    end
  end
  return table.concat(out)
end

-- Runs until q or Ctrl+C. frame(key) returns what to write, or draws.
function scene.run(frame)
  -- The page makes this file while the terminal is on the PicoCalc's screen.
  local seen = os.getenv("SEEN")
  local function watched()
    local file = not seen or io.open(seen)
    if file and seen then file:close() end
    return file
  end
  local function loop()
    local n = 0
    while true do
      -- Waits up to a tenth of a second, which is what paces the frames.
      local key = io.read(1)
      if key == "q" or key == "\3" then return end
      n = n + 1
      if n % 10 == 2 and not watched() then
        n = 1
        os.execute("sleep 1")
      else
        cells = {}
        local drawn = frame(key)
        io.write(drawn or scene.changes())
        io.flush()
      end
    end
  end
  math.randomseed(os.time())
  os.execute("stty -icanon -echo -isig min 0 time 1")
  io.write("\27[?1049h\27[?25l\27[0m\27[2J")
  local ok, err = pcall(loop)
  io.write("\27[0m\27[?25h\27[?1049l")
  io.flush()
  os.execute("stty sane iutf8")
  if not ok then io.stderr:write(tostring(err), "\n") end
end

return scene
