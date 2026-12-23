// アプリのアイコン（Dock・Finder に出る絵）の assets/app-icon.png を、ロゴの assets/icon.png から作る道具です。
// ロゴを暗い角丸の板に載せます。macOS に付いている物だけを使います。ロゴを変えたときだけ、手で流します。
//
//   mkdir -p target/native
//   swiftc -O -o target/native/app-icon scripts/app-icon.swift
//   target/native/app-icon assets/icon.png assets/app-icon.png
//
// 各大きさに縮めて .icns にするのは scripts/package-macos.sh です。
import AppKit

let size = 1024
let center: Float = 511.5
let sRGB = CGColorSpace(name: CGColorSpace.sRGB)!
let premultiplied = CGImageAlphaInfo.premultipliedLast.rawValue

func fail(_ message: String) -> Never {
  FileHandle.standardError.write(Data("\(message)\n".utf8))
  exit(1)
}

func load(_ path: String) -> CGImage {
  guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
    let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
  else { fail("\(path) を読み込めません。") }
  return image
}

func save(_ image: CGImage, _ path: String) {
  guard let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]),
    (try? png.write(to: URL(fileURLWithPath: path))) != nil
  else { fail("\(path) に書き込めません。") }
}

func bitmap(_ bytes: UnsafeMutablePointer<UInt8>, _ side: Int) -> CGContext {
  CGContext(
    data: bytes, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side * 4,
    space: sRGB, bitmapInfo: premultiplied)!
}

func image(_ bytes: [UInt8], _ side: Int) -> CGImage {
  var bytes = bytes
  return bytes.withUnsafeMutableBufferPointer { bitmap($0.baseAddress!, side).makeImage()! }
}

/// 絵を 1024×1024 の、アルファを掛けた RGBA にする。
func pixels(_ source: CGImage) -> [UInt8] {
  var bytes = [UInt8](repeating: 0, count: size * size * 4)
  bytes.withUnsafeMutableBufferPointer {
    let context = bitmap($0.baseAddress!, size)
    context.interpolationQuality = .high
    context.draw(source, in: CGRect(x: 0, y: 0, width: size, height: size))
  }
  return bytes
}

/// 板の輪郭。macOS の標準のアプリのアイコンを測った物で、中心からの半径を、真横から斜め 45° まで 1° おきに持つ。
/// 残りの向きは対称。板の大きさは 1024 の中の 824。この形から外れると、macOS が灰色の板に載せ直すことがある。
let outline: [Float] = [
  411.94, 411.99, 412.19, 412.49, 412.94, 413.54, 414.19, 415.04, 415.99, 417.08, 418.28, 419.63,
  421.13, 422.78, 424.53, 426.48, 428.53, 430.73, 433.08, 435.53, 438.13, 440.78, 443.48, 446.48,
  449.63, 452.58, 455.93, 458.97, 462.17, 465.37, 468.67, 471.62, 474.77, 477.62, 480.27, 483.17,
  485.00, 487.07, 488.57, 490.27, 491.27, 492.52, 493.07, 493.77, 493.97, 494.32,
]

func radius(_ dx: Float, _ dy: Float) -> Float {
  let x = abs(dx)
  let y = abs(dy)
  let degree = atan2(min(x, y), max(x, y)) * 180 / .pi
  let i = min(outline.count - 2, Int(degree))
  let t = degree - Float(i)
  return outline[i] * (1 - t) + outline[i + 1] * t
}

func smooth(_ from: Float, _ to: Float, _ x: Float) -> Float {
  let t = max(0, min(1, (x - from) / (to - from)))
  return t * t * (3 - 2 * t)
}

func blur(_ source: [Float], _ sigma: Float) -> [Float] {
  let reach = Int(3 * sigma) + 1
  var kernel = (-reach...reach).map { exp(-Float($0 * $0) / (2 * sigma * sigma)) }
  let total = kernel.reduce(0, +)
  kernel = kernel.map { $0 / total }
  func pass(_ a: [Float], _ step: Int, _ position: (Int) -> Int) -> [Float] {
    var out = [Float](repeating: 0, count: a.count)
    for i in 0..<a.count {
      let p = position(i)
      for k in max(-reach, -p)...min(reach, size - 1 - p) { out[i] += kernel[k + reach] * a[i + k * step] }
    }
    return out
  }
  return pass(pass(source, 1) { $0 % size }, size) { $0 / size }
}

/// ロゴを、中心をそろえて `scale` 倍にする（Catmull-Rom）。
func scaled(_ source: [Float], _ scale: Float) -> [Float] {
  func weights(_ t: Float) -> [Float] {
    [
      (-t + 2 * t * t - t * t * t) / 2, (2 - 5 * t * t + 3 * t * t * t) / 2,
      (t + 4 * t * t - 3 * t * t * t) / 2, (-t * t + t * t * t) / 2,
    ]
  }
  var out = [Float](repeating: 0, count: source.count)
  let limit = Float(size)
  for y in 0..<size {
    for x in 0..<size {
      let sx = (Float(x) - center) / scale + center
      let sy = (Float(y) - center) / scale + center
      if sx < -1 || sy < -1 || sx > limit || sy > limit { continue }
      let (fx, fy) = (floor(sx), floor(sy))
      let (wx, wy) = (weights(sx - fx), weights(sy - fy))
      var sum: [Float] = [0, 0, 0, 0]
      for j in 0..<4 {
        let row = max(0, min(size - 1, Int(fy) + j - 1))
        for i in 0..<4 {
          let column = max(0, min(size - 1, Int(fx) + i - 1))
          for c in 0..<4 { sum[c] += wx[i] * wy[j] * source[(row * size + column) * 4 + c] }
        }
      }
      let alpha = max(0, min(1, sum[3]))
      let at = (y * size + x) * 4
      for c in 0..<3 { out[at + c] = max(0, min(alpha, sum[c])) }
      out[at + 3] = alpha
    }
  }
  return out
}

func plate(_ input: String, _ output: String) {
  var logo = pixels(load(input)).map { Float($0) / 255 }
  // ロゴの背景に薄く残る濁りを消す。
  for i in 0..<size * size {
    let keep = smooth(0.012, 0.07, logo[i * 4 + 3])
    for c in 0..<4 { logo[i * 4 + c] *= keep }
  }
  logo = scaled(logo, 0.8)

  var mask = [Float](repeating: 0, count: size * size)
  for i in 0..<mask.count {
    let (dx, dy) = (Float(i % size) - center, Float(i / size) - center)
    mask[i] = max(0, min(1, radius(dx, dy) - hypot(dx, dy) + 0.5))
  }
  // 影は、標準のアイコンに合わせて、下に 8・ぼけ 14・黒 25.5%。
  let shadow = blur(mask, 14)
  let top: [Float] = [34, 42, 66].map { $0 / 255 }
  let bottom: [Float] = [10, 14, 28].map { $0 / 255 }
  var bytes = [UInt8](repeating: 0, count: size * size * 4)
  for i in 0..<mask.count {
    let (x, y) = (i % size, i / size)
    let (dx, dy) = (Float(x) - center, Float(y) - center)
    let t = max(0, min(1, Float(y - 100) / 824))
    // 板の縁の、2px の淡い光。上ほど明るい。
    let edge = max(0, 1 - abs(radius(dx, dy) - hypot(dx, dy) - 1.5) / 2)
    let glow = max(0, edge * 0.35 * (0.55 - 0.45 * dy / 420))
    for c in 0..<3 {
      var value = logo[i * 4 + c] + (top[c] * (1 - t) + bottom[c] * t) * (1 - logo[i * 4 + 3])
      value += (1 - value) * glow
      bytes[i * 4 + c] = UInt8(max(0, min(255, value * mask[i] * 255 + 0.5)))
    }
    let under = y >= 8 ? shadow[(y - 8) * size + x] * 0.255 : 0
    bytes[i * 4 + 3] = UInt8(max(0, min(255, (mask[i] + under * (1 - mask[i])) * 255 + 0.5)))
  }
  save(image(bytes, size), output)
}

guard CommandLine.arguments.count == 3 else { fail("使い方: app-icon ロゴ.png 出力.png") }
plate(CommandLine.arguments[1], CommandLine.arguments[2])
