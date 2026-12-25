#let red = rgb("f5160c")
#let paper = rgb("101010")
#let ink = rgb("e8e8e8")
#let rule = rgb("4a4a4a")
#set document(title: [hex reference manual], date: none)
#set text(font: "Ioskeley Mono", size: 9pt, fill: black, lang: "en")

#page(paper: "a4", fill: red, margin: 16mm)[
  #image("mark.svg", height: 12mm)
  #v(1fr)
  #set par(leading: .32em)
  #text(size: 62pt, weight: "bold", tracking: -.045em)[hex\ reference\ manual]
  #v(8mm)
  #text(size: 12pt, weight: "medium")[$subtitle$]
]

#set text(fill: ink)
#show strong: set text(fill: white)
#show image: it => box(clip: true, radius: 5pt, stroke: .7pt + rgb("b4b4b4"), it)
#set page(
  paper: "a4",
  fill: paper,
  margin: (top: 22mm, bottom: 20mm, left: 20mm, right: 20mm),
  header: context {
    let earlier = query(selector(heading.where(level: 1)).before(here()))
    let opening = query(heading.where(level: 1)).filter(it => it.location().page() == here().page())
    let chapter = if opening.len() > 0 { opening.first() } else if earlier.len() > 0 { earlier.last() }
    set text(size: 7.5pt)
    grid(columns: (1fr, auto), if chapter != none { chapter.body }, [hex $version$])
    v(-5pt)
    line(length: 100%, stroke: .6pt + rule)
  },
  footer: context align(right, text(size: 8pt, counter(page).display("1"))),
)
#counter(page).update(1)
#show raw: set text(font: "Ioskeley Mono", size: 8.6pt, weight: "medium")
#show raw.where(block: false): box.with(radius: 2pt, stroke: .5pt + rgb("7a7a7a"), inset: (x: 2.5pt), outset: (y: 2pt))
#set par(leading: .7em, spacing: 1em)
#set list(marker: text(fill: red)[•], spacing: .85em)
#set heading(numbering: "1.1")
#show heading: set block(sticky: true)
#show heading: set text(fill: white)
#show figure: set align(left)
#set table(align: left + top, stroke: (x, y) => (bottom: if y == 0 { 1.4pt + rule } else { .4pt + rule }), inset: (left: 0pt, right: 8pt, y: 5pt))
#set table.cell(breakable: false)
#show table: set text(size: 8.4pt)
#show table: set align(left)
#show table.cell.where(y: 0): set text(weight: "bold")
#show figure.where(kind: table): set block(breakable: true)
#show link: it => if type(it.dest) == str { underline(offset: 2pt, it) } else { it }
#show heading.where(level: 1): it => {
  pagebreak(weak: true)
  block(below: 9mm, {
    set text(size: 30pt, tracking: -.035em)
    set par(leading: .35em)
    text(fill: red, counter(heading).display("1"))
    linebreak()
    it.body
  })
}
#show heading.where(level: 2): it => block(above: 9mm, below: 4mm, {
  line(length: 100%, stroke: 1.4pt + rule)
  v(-.4mm)
  set text(size: 13pt)
  text(fill: red, counter(heading).display("1.1"))
  h(.5em)
  it.body
})
#show heading.where(level: 3): it => block(above: 6mm, below: 3mm, text(size: 10pt, it.body))

#{
  set par(leading: .55em)
  text(size: 30pt, weight: "bold", tracking: -.035em)[contents]
  v(2mm)
  set text(size: 8.2pt)
  show outline.entry.where(level: 1): set block(above: 3.4mm)
  show outline.entry.where(level: 1): set text(weight: "bold", size: 9pt, fill: white)
  columns(2, gutter: 10mm, outline(title: none, depth: 2, indent: 1em))
}

$body$
