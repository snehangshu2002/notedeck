/**
 * What the LaTeX editor suggests (see latex-complete.js). Data only.
 *
 * COMMANDS: one per line, `name{}{} detail`. `{}` and `[]` are places to fill in, with the text that
 * stands there first, if any. `␣` is a space. `+` and `++` in front rank a command higher.
 * SYMBOLS: `name preview` pairs of commands without arguments.
 */

const COMMANDS = String.raw`
documentclass[]{} document class
++documentclass{} document class
++usepackage{} load a package
usepackage[]{} load a package with options
RequirePackage{} load a package (class files)
title{} document title
author{} document author
date{} document date
thanks{} footnote in the title
+maketitle print the title
+tableofcontents table of contents
listoffigures list of figures
listoftables list of tables
lstlistoflistings list of listings
appendix start the appendix
frontmatter roman pages (book)
mainmatter arabic pages (book)
backmatter unnumbered chapters (book)
input{} insert a file
include{} insert a file on a new page
includeonly{} limit which files are included
bibliography{} BibTeX files
bibliographystyle{} BibTeX style
addbibresource{} biblatex file
printbibliography print the references (biblatex)
printbibliography[heading=bibintoc] references, with options
nocite{} list without citing
graphicspath{} folders with pictures
pagestyle{} header and footer style
thispagestyle{} style of this page
pagenumbering{arabic} page number style
geometry{margin=2.5cm} page margins (geometry)
hypersetup{} hyperref options
setlength{}{} set a length
addtolength{}{} add to a length
newlength{} new length
settowidth{}{} length from the width of a text
setcounter{}{} set a counter
addtocounter{}{} add to a counter
newcounter{} new counter
stepcounter{} add one to a counter
refstepcounter{} step a counter that can be referenced
value{} value of a counter
arabic{} counter as 1, 2, 3
roman{} counter as i, ii, iii
Roman{} counter as I, II, III
alph{} counter as a, b, c
Alph{} counter as A, B, C
numberwithin{equation}{section} number inside sections
counterwithin{}{} reset a counter with another
makeatletter allow @ in names
makeatother end of @ in names
AtBeginDocument{} run at the start of the document
AtEndDocument{} run at the end of the document
markboth{}{} set both running heads
markright{} set the right running head
fancyhf{} clear header and footer (fancyhdr)
fancyhead[L]{} header (fancyhdr)
fancyfoot[C]{} footer (fancyhdr)
lhead{} left header (fancyhdr)
chead{} centre header (fancyhdr)
rhead{} right header (fancyhdr)
lfoot{} left footer (fancyhdr)
cfoot{} centre footer (fancyhdr)
rfoot{} right footer (fancyhdr)
thepage page number
thesection section number
theequation equation number
thefigure figure number
thetable table number
today date of today
part{} part heading
chapter{} chapter heading
chapter*{} chapter, no number
++section{} section heading
section*{} section, no number
++subsection{} subsection heading
subsection*{} subsection, no number
+subsubsection{} subsubsection heading
subsubsection*{} subsubsection, no number
+paragraph{} paragraph heading
subparagraph{} subparagraph heading
addcontentsline{toc}{section}{} add to the contents
phantomsection anchor for a link (hyperref)
++textbf{} bold
++textit{} italic
+emph{} emphasis
+underline{} underline
+texttt{} typewriter
textsc{} small capitals
textsf{} sans serif
textrm{} roman
textsl{} slanted
textup{} upright
textmd{} medium weight
textnormal{} document font
textsuperscript{} raised text
textsubscript{} lowered text
uppercase{} upper case
MakeUppercase{} upper case
MakeLowercase{} lower case
sout{} strike through (ulem)
uline{} underline that breaks (ulem)
uwave{} wavy underline (ulem)
hl{} highlight (soul)
st{} strike through (soul)
enquote{} quotation marks (csquotes)
textquote[]{} quoted text (csquotes)
foreignlanguage{}{} text in another language (babel)
selectlanguage{} switch language (babel)
bfseries bold from here
mdseries medium weight from here
itshape italic from here
slshape slanted from here
scshape small capitals from here
upshape upright from here
rmfamily roman from here
sffamily sans serif from here
ttfamily typewriter from here
normalfont document font from here
fontsize{}{} font size and line height
selectfont use the chosen font
tiny size 1 of 10
scriptsize size 2 of 10
footnotesize size 3 of 10
small size 4 of 10
normalsize size 5 of 10
large size 6 of 10
Large size 7 of 10
LARGE size 8 of 10
huge size 9 of 10
Huge size 10 of 10
centering centre from here
raggedright align left from here
raggedleft align right from here
centerline{} centred line
newpage new page
clearpage new page, floats first
cleardoublepage new right-hand page
pagebreak page break
nopagebreak no page break here
newline new line
linebreak line break
nolinebreak no line break here
par new paragraph
noindent no indentation
indent indentation
hspace{} horizontal space
hspace*{} horizontal space, kept at a break
vspace{} vertical space
vspace*{} vertical space, kept at a break
hfill stretching space
vfill stretching vertical space
dotfill dots up to the margin
hrulefill rule up to the margin
smallskip small vertical space
medskip medium vertical space
bigskip big vertical space
+quad space of 1 em
qquad space of 2 em
enspace space of 0.5 em
thinspace thin space
negthinspace negative thin space
enskip space of 0.5 em
hskip horizontal skip (TeX)
vskip vertical skip (TeX)
phantom{} space as large as the text
hphantom{} space as wide as the text
vphantom{} space as high as the text
smash{} text without height
strut invisible line height
mbox{} text kept on one line
hyphenation{} where words may break
sloppy loose line breaking
linespread{} line spacing
onehalfspacing line spacing 1.5 (setspace)
doublespacing double spacing (setspace)
singlespacing single spacing (setspace)
baselinestretch line spacing factor
baselineskip distance between lines
parindent paragraph indentation
parskip space between paragraphs
textwidth width of the text
+linewidth width of the current line
columnwidth width of the column
paperwidth width of the paper
paperheight height of the paper
textheight height of the text
twocolumn two columns from here
onecolumn one column from here
columnbreak column break (multicol)
++item␣ list entry
item[]␣ list entry with a label
setlist{} list options (enumitem)
itemsep space between entries
labelitemi mark of entries
labelenumi number of entries
+caption{} caption
caption[]{} caption with a short form
caption*{} caption without a number (caption)
captionof{figure}{} caption outside a float (caption)
captionsetup{} caption options (caption)
subcaption{} caption of a part (subcaption)
subcaptionbox{}{} box with a caption (subcaption)
++includegraphics[width=\linewidth]{} picture (graphicx)
includegraphics{} picture (graphicx)
includesvg{} SVG picture (svg)
includepdf[pages=-]{} pages of a PDF (pdfpages)
scalebox{}{} scale (graphicx)
resizebox{\linewidth}{!}{} fit to a size (graphicx)
rotatebox{}{} rotate (graphicx)
reflectbox{} mirror (graphicx)
FloatBarrier keep floats before here (placeins)
listof{}{} list of floats (float)
floatstyle{} float style (float)
hline horizontal rule
cline{} rule under some columns
multicolumn{}{c}{} cell over several columns
multirow{}{*}{} cell over several rows (multirow)
+toprule top rule (booktabs)
+midrule middle rule (booktabs)
+bottomrule bottom rule (booktabs)
cmidrule{} rule under some columns (booktabs)
cmidrule(lr){} shortened rule (booktabs)
addlinespace extra space between rows (booktabs)
specialrule{}{}{} rule with its own size (booktabs)
arraystretch row height factor
tabcolsep space between columns
arraybackslash allow \\ in a column (array)
newcolumntype{}{} new column type (array)
rowcolor{} colour of a row (colortbl)
columncolor{} colour of a column (colortbl)
cellcolor{} colour of a cell (colortbl)
rowcolors{}{}{} alternating row colours (xcolor)
makecell{} cell with line breaks (makecell)
thead{} heading cell (makecell)
tablehead{} heading of a long table
endhead end of a long table's head (longtable)
endfirsthead end of the first head (longtable)
endfoot end of a long table's foot (longtable)
endlastfoot end of the last foot (longtable)
++label{} name to refer to
++ref{} number of a label
+eqref{} number of an equation (amsmath)
+pageref{} page of a label
+autoref{} number with its kind (hyperref)
nameref{} title of a label (hyperref)
hyperref[]{} link to a label (hyperref)
+cref{} number with its kind (cleveref)
+Cref{} the same, at the start of a sentence (cleveref)
crefrange{}{} range of labels (cleveref)
Crefrange{}{} range, at the start of a sentence (cleveref)
cpageref{} page with its name (cleveref)
labelcref{} number only (cleveref)
namecref{} kind only (cleveref)
crefname{}{}{} name of a kind (cleveref)
Crefname{}{}{} name of a kind, upper case (cleveref)
vref{} number and page (varioref)
++cite{} citation
cite[]{} citation with a note
+citep{} citation in brackets (natbib)
+citet{} citation in the text (natbib)
citep*{} in brackets, all authors (natbib)
citet*{} in the text, all authors (natbib)
citep[][]{} in brackets, with notes (natbib)
citealt{} in the text, no brackets (natbib)
citealp{} in brackets, no brackets around (natbib)
citeauthor{} authors
citeyear{} year
citeyearpar{} year in brackets (natbib)
citetitle{} title (biblatex)
citeurl{} address (biblatex)
setcitestyle{} citation style (natbib)
+parencite{} citation in brackets (biblatex)
+textcite{} citation in the text (biblatex)
autocite{} citation as the style wants (biblatex)
footcite{} citation in a footnote (biblatex)
fullcite{} whole entry (biblatex)
footfullcite{} whole entry in a footnote (biblatex)
smartcite{} footnote or brackets (biblatex)
supercite{} raised citation (biblatex)
bibitem{} entry of the bibliography
newblock part of a bibliography entry
+url{} web address
+href{}{} link (hyperref)
nolinkurl{} address without a link (hyperref)
hyperlink{}{} link to a target (hyperref)
hypertarget{}{} target of a link (hyperref)
texorpdfstring{}{} text for PDF bookmarks (hyperref)
pdfbookmark{}{} PDF bookmark (hyperref)
+footnote{} footnote
footnotemark number of a footnote
footnotetext{} text of a footnote
marginpar{} note in the margin
marginnote{} note in the margin (marginnote)
endnote{} endnote (endnotes)
todo{} note to do (todonotes)
todo[inline]{} note to do, in the text (todonotes)
missingfigure{} placeholder picture (todonotes)
fbox{} box with a frame
framebox{} box with a frame
makebox[]{} box of a width
parbox{\linewidth}{} paragraph box
raisebox{}{} raise a box
colorbox{}{} box with a colour (xcolor)
fcolorbox{}{}{} framed box with a colour (xcolor)
rule{\linewidth}{0.4pt} rule
fboxsep space inside frames
fboxrule thickness of frames
newsavebox{} new box
sbox{}{} store in a box
usebox{} print a stored box
textcolor{}{} coloured text (xcolor)
color{} colour from here (xcolor)
definecolor{}{HTML}{} new colour (xcolor)
colorlet{}{} colour from another (xcolor)
pagecolor{} page colour (xcolor)
verb|| text as typed
lstinline|| code in the text (listings)
mintinline{}{} code in the text (minted)
lstset{} listings options
lstinputlisting[]{} code from a file (listings)
inputminted{}{} code from a file (minted)
verbatiminput{} file as typed (verbatim)
usemintedstyle{} code style (minted)
++newcommand{\name}{} new command
newcommand{\name}[1]{} new command with arguments
renewcommand{\name}{} change a command
providecommand{\name}{} new command, if missing
newenvironment{}{}{} new environment
renewenvironment{}{}{} change an environment
NewDocumentCommand{\name}{m}{} new command with an argument list
RenewDocumentCommand{\name}{m}{} change a command, with an argument list
NewDocumentEnvironment{}{}{}{} new environment with an argument list
def define (TeX)
let copy a command (TeX)
DeclareMathOperator{\name}{} new operator (amsmath)
DeclareMathOperator*{\name}{} new operator with limits (amsmath)
DeclarePairedDelimiter{\name}{}{} new delimiters (mathtools)
newtheorem{}{} new theorem kind
newtheorem{}{}[section] theorem numbered in sections
newtheorem*{}{} theorem without a number (amsthm)
theoremstyle{definition} style of new theorems (amsthm)
ensuremath{} math in any mode
xspace space if needed (xspace)
ifthenelse{}{}{} condition (ifthen)
newif new switch (TeX)
relax do nothing (TeX)
expandafter expand later (TeX)
csname command from text (TeX)
endcsname end of csname (TeX)
protect protect in moving text
qedhere end mark in this line (amsthm)
qedsymbol end mark (amsthm)
++frac{}{} fraction
+dfrac{}{} large fraction (amsmath)
+tfrac{}{} small fraction (amsmath)
cfrac{}{} continued fraction (amsmath)
sfrac{}{} slanted fraction (xfrac)
nicefrac{}{} slanted fraction (nicefrac)
binom{}{} binomial (amsmath)
dbinom{}{} large binomial (amsmath)
tbinom{}{} small binomial (amsmath)
genfrac{}{}{}{}{}{} any fraction (amsmath)
++sqrt{} square root
sqrt[]{} n-th root
+text{} text in math (amsmath)
intertext{} text between lines (amsmath)
shortintertext{} text between lines (mathtools)
tag{} own equation number (amsmath)
tag*{} own number, no brackets (amsmath)
notag no number here (amsmath)
+nonumber no number here
substack{} lines under an operator (amsmath)
sideset{}{} marks beside an operator (amsmath)
overset{}{} put above (amsmath)
underset{}{} put below (amsmath)
stackrel{}{} put above a relation
overbrace{} brace above ⏞
underbrace{} brace below ⏟
overline{} line above
overrightarrow{} arrow above
overleftarrow{} arrow above, to the left
overleftrightarrow{} arrow above, both ways (amsmath)
underrightarrow{} arrow below (amsmath)
underleftarrow{} arrow below, to the left (amsmath)
overbracket{} bracket above (mathtools)
underbracket{} bracket below (mathtools)
xrightarrow{} arrow with text ⟶ (amsmath)
xleftarrow{} arrow with text ⟵ (amsmath)
xRightarrow{} double arrow with text (mathtools)
xmapsto{} maps to, with text (mathtools)
boxed{} frame around math (amsmath)
cancel{} strike out (cancel)
bcancel{} strike out, other way (cancel)
xcancel{} cross out (cancel)
cancelto{}{} strike out with a value (cancel)
operatorname{} operator in roman (amsmath)
operatorname*{} operator with limits (amsmath)
limits limits above and below
nolimits limits beside
displaystyle display size
textstyle text size
scriptstyle script size
scriptscriptstyle smallest size
allowdisplaybreaks let equations break over pages (amsmath)
mathbb{} blackboard bold ℝ
mathcal{} calligraphic 𝒜
mathfrak{} fraktur 𝔄
mathscr{} script 𝒮 (mathrsfs)
+mathbf{} bold 𝐱
+mathrm{} roman
mathit{} italic
mathsf{} sans serif
mathtt{} typewriter
mathnormal{} normal math font
boldsymbol{} bold symbol (amsmath)
bm{} bold symbol (bm)
pmb{} poor man's bold (amsmath)
unboldmath normal math
boldmath bold math
hat{} accent x̂
widehat{} wide hat
tilde{} accent x̃
widetilde{} wide tilde
bar{} accent x̄
+vec{} accent x⃗
dot{} accent ẋ
ddot{} accent ẍ
dddot{} three dots (amsmath)
ddddot{} four dots (amsmath)
acute{} accent x́
grave{} accent x̀
breve{} accent x̆
check{} accent x̌
mathring{} accent x̊
bigl large delimiter, left
bigr large delimiter, right
Bigl larger delimiter, left
Bigr larger delimiter, right
biggl very large delimiter, left
biggr very large delimiter, right
Biggl largest delimiter, left
Biggr largest delimiter, right
big large delimiter
Big larger delimiter
bigg very large delimiter
Bigg largest delimiter
middle delimiter between left and right
pmod{} (mod n)
pod{} (n)
not strike through the next relation
mathop{} treat as an operator
mathbin{} treat as a binary operator
mathrel{} treat as a relation
mathord{} treat as an ordinary symbol
mathopen{} treat as an opening delimiter
mathclose{} treat as a closing delimiter
hdotsfor{} dots across columns (amsmath)
prescript{}{}{} marks on the left (mathtools)
mathclap{} no width (mathtools)
num{} number (siunitx)
unit{} unit (siunitx)
+qty{}{} number and unit (siunitx)
qtyrange{}{}{} range with a unit (siunitx)
qtylist{}{} list with a unit (siunitx)
numrange{}{} range of numbers (siunitx)
numlist{} list of numbers (siunitx)
numproduct{} product of numbers (siunitx)
ang{} angle (siunitx)
si{} unit (siunitx 2)
SI{}{} number and unit (siunitx 2)
SIrange{}{}{} range with a unit (siunitx 2)
sisetup{} siunitx options
DeclareSIUnit{\name}{} new unit (siunitx)
per divided by (siunitx)
squared power of 2 (siunitx)
cubed power of 3 (siunitx)
tothe{} power (siunitx)
metre m (siunitx)
meter m (siunitx)
gram g (siunitx)
kilogram kg (siunitx)
second s (siunitx)
minute min (siunitx)
hour h (siunitx)
ampere A (siunitx)
kelvin K (siunitx)
mole mol (siunitx)
candela cd (siunitx)
celsius °C (siunitx)
degreeCelsius °C (siunitx)
hertz Hz (siunitx)
newton N (siunitx)
pascal Pa (siunitx)
joule J (siunitx)
watt W (siunitx)
coulomb C (siunitx)
volt V (siunitx)
farad F (siunitx)
ohm Ω (siunitx)
siemens S (siunitx)
weber Wb (siunitx)
tesla T (siunitx)
henry H (siunitx)
litre l (siunitx)
electronvolt eV (siunitx)
percent % (siunitx)
pico 10⁻¹² (siunitx)
nano 10⁻⁹ (siunitx)
micro 10⁻⁶ (siunitx)
milli 10⁻³ (siunitx)
centi 10⁻² (siunitx)
deci 10⁻¹ (siunitx)
kilo 10³ (siunitx)
mega 10⁶ (siunitx)
giga 10⁹ (siunitx)
tera 10¹² (siunitx)
frametitle{} slide title (beamer)
framesubtitle{} slide subtitle (beamer)
subtitle{} subtitle (beamer)
institute{} institute (beamer)
usetheme{} theme (beamer)
usecolortheme{} colour theme (beamer)
usefonttheme{} font theme (beamer)
titlepage title slide (beamer)
pause show the rest later (beamer)
alert{} highlighted text (beamer)
only<>{} only on some slides (beamer)
onslide<>{} from some slides on (beamer)
uncover<>{} uncover on some slides (beamer)
visible<>{} visible on some slides (beamer)
note{} speaker note (beamer)
setbeamertemplate{}{} change a part of the theme (beamer)
setbeamercolor{}{} change a colour (beamer)
usetikzlibrary{} TikZ library
tikz{} small TikZ picture
tikzset{} TikZ styles
draw draw a path (TikZ)
fill fill a path (TikZ)
filldraw draw and fill a path (TikZ)
node node (TikZ)
coordinate named point (TikZ)
path path (TikZ)
clip clip to a path (TikZ)
foreach loop (TikZ)
addplot plot (pgfplots)
addlegendentry{} legend entry (pgfplots)
pgfplotsset{} plot options (pgfplots)
State step (algpseudocode)
If{} if (algpseudocode)
ElsIf{} else if (algpseudocode)
Else else (algpseudocode)
EndIf end of if (algpseudocode)
For{} for (algpseudocode)
ForAll{} for all (algpseudocode)
EndFor end of for (algpseudocode)
While{} while (algpseudocode)
EndWhile end of while (algpseudocode)
Repeat repeat (algpseudocode)
Until{} until (algpseudocode)
Function{}{} function (algpseudocode)
EndFunction end of function (algpseudocode)
Procedure{}{} procedure (algpseudocode)
EndProcedure end of procedure (algpseudocode)
Call{}{} call (algpseudocode)
Return return (algpseudocode)
Require input condition (algpseudocode)
Ensure result (algpseudocode)
Comment{} comment (algpseudocode)
newacronym{}{}{} new acronym (glossaries)
newglossaryentry{}{} new glossary entry (glossaries)
gls{} glossary term (glossaries)
Gls{} glossary term, upper case (glossaries)
glspl{} glossary term, plural (glossaries)
printglossaries print the glossary (glossaries)
makeglossaries prepare the glossary (glossaries)
index{} index entry
makeindex prepare the index
printindex print the index
blindtext filler text (blindtext)
lipsum[1] filler text (lipsum)
`;

const SYMBOLS = String.raw`
+alpha α +beta β +gamma γ +delta δ +epsilon ϵ +varepsilon ε zeta ζ eta η +theta θ vartheta ϑ iota ι
kappa κ varkappa ϰ +lambda λ +mu μ nu ν xi ξ +pi π varpi ϖ +rho ρ varrho ϱ +sigma σ varsigma ς +tau τ
upsilon υ +phi ϕ +varphi φ chi χ +psi ψ +omega ω digamma ϝ
Gamma Γ +Delta Δ Theta Θ Lambda Λ Xi Ξ Pi Π +Sigma Σ Upsilon Υ Phi Φ Psi Ψ +Omega Ω
varGamma 𝛤 varDelta 𝛥 varTheta 𝛩 varLambda 𝛬 varXi 𝛯 varPi 𝛱 varSigma 𝛴 varUpsilon 𝛶 varPhi 𝛷
varPsi 𝛹 varOmega 𝛺 aleph ℵ beth ℶ gimel ℷ daleth ℸ
+pm ± mp ∓ +times × div ÷ +cdot ⋅ ast ∗ star ⋆ circ ∘ bullet ∙ +cap ∩ +cup ∪ uplus ⊎ sqcap ⊓ sqcup ⊔
vee ∨ wedge ∧ lor ∨ land ∧ setminus ∖ smallsetminus ∖ wr ≀ amalg ⨿ diamond ⋄ bigtriangleup △
bigtriangledown ▽ triangleleft ◁ triangleright ▷ oplus ⊕ ominus ⊖ otimes ⊗ oslash ⊘ odot ⊙ bigcirc ◯
dagger † ddagger ‡ lhd ⊲ rhd ⊳ unlhd ⊴ unrhd ⊵ dotplus ∔ centerdot ⋅ intercal ⊺ boxplus ⊞ boxminus ⊟
boxtimes ⊠ boxdot ⊡ ltimes ⋉ rtimes ⋊ leftthreetimes ⋋ rightthreetimes ⋌ curlyvee ⋎ curlywedge ⋏
barwedge ⊼ veebar ⊻ doublebarwedge ⩞ circleddash ⊝ circledast ⊛ circledcirc ⊚ divideontimes ⋇ Cap ⋒ Cup ⋓
+leq ≤ +geq ≥ le ≤ ge ≥ +neq ≠ ne ≠ ll ≪ gg ≫ lll ⋘ ggg ⋙ leqslant ⩽ geqslant ⩾ leqq ≦ geqq ≧ lesssim ≲
gtrsim ≳ lessapprox ⪅ gtrapprox ⪆ lessgtr ≶ gtrless ≷ lesseqgtr ⋚ gtreqless ⋛ lessdot ⋖ gtrdot ⋗
nless ≮ ngtr ≯ nleq ≰ ngeq ≱ lneq ⪇ gneq ⪈ lneqq ≨ gneqq ≩ lnsim ⋦ gnsim ⋧
prec ≺ succ ≻ preceq ⪯ succeq ⪰ precsim ≾ succsim ≿ preccurlyeq ≼ succcurlyeq ≽ nprec ⊀ nsucc ⊁
+equiv ≡ sim ∼ nsim ≁ simeq ≃ +approx ≈ approxeq ≊ thickapprox ≈ thicksim ∼ cong ≅ ncong ≇ doteq ≐
doteqdot ≑ fallingdotseq ≒ risingdotseq ≓ triangleq ≜ circeq ≗ eqcirc ≖ bumpeq ≏ Bumpeq ≎ asymp ≍
propto ∝ varpropto ∝ coloneqq ≔ eqqcolon ≕ backsim ∽ backsimeq ⋍ between ≬ pitchfork ⋔
+subset ⊂ supset ⊃ +subseteq ⊆ supseteq ⊇ nsubseteq ⊈ nsupseteq ⊉ subsetneq ⊊ supsetneq ⊋ subseteqq ⫅
supseteqq ⫆ Subset ⋐ Supset ⋑ sqsubset ⊏ sqsupset ⊐ sqsubseteq ⊑ sqsupseteq ⊒ +in ∈ ni ∋ +notin ∉
vdash ⊢ dashv ⊣ models ⊨ vDash ⊨ Vdash ⊩ Vvdash ⊪ nvdash ⊬ nvDash ⊭ nVdash ⊮ nVDash ⊯ perp ⊥
mid ∣ nmid ∤ parallel ∥ nparallel ∦ shortmid ∣ shortparallel ∥ smile ⌣ frown ⌢ bowtie ⋈ trianglelefteq ⊴
trianglerighteq ⊵ ntriangleleft ⋪ ntriangleright ⋫ ntrianglelefteq ⋬ ntrianglerighteq ⋭ vartriangleleft ⊲
vartriangleright ⊳ blacktriangleleft ◀ blacktriangleright ▶ therefore ∴ because ∵
+to → gets ← +rightarrow → +leftarrow ← +leftrightarrow ↔ +Rightarrow ⇒ +Leftarrow ⇐ +Leftrightarrow ⇔
uparrow ↑ downarrow ↓ updownarrow ↕ Uparrow ⇑ Downarrow ⇓ Updownarrow ⇕ longrightarrow ⟶ longleftarrow ⟵
longleftrightarrow ⟷ Longrightarrow ⟹ Longleftarrow ⟸ Longleftrightarrow ⟺ +implies ⟹ impliedby ⟸ +iff ⟺
+mapsto ↦ longmapsto ⟼ nearrow ↗ searrow ↘ swarrow ↙ nwarrow ↖ hookrightarrow ↪ hookleftarrow ↩
rightharpoonup ⇀ rightharpoondown ⇁ leftharpoonup ↼ leftharpoondown ↽ rightleftharpoons ⇌
leftrightharpoons ⇋ upharpoonright ↾ upharpoonleft ↿ downharpoonright ⇂ downharpoonleft ⇃ leadsto ⇝
rightsquigarrow ⇝ leftrightsquigarrow ↭ rightrightarrows ⇉ leftleftarrows ⇇ upuparrows ⇈
downdownarrows ⇊ rightleftarrows ⇄ leftrightarrows ⇆ twoheadrightarrow ↠ twoheadleftarrow ↞
rightarrowtail ↣ leftarrowtail ↢ dashrightarrow ⇢ dashleftarrow ⇠ Rrightarrow ⇛ Lleftarrow ⇚
curvearrowright ↷ curvearrowleft ↶ circlearrowright ↻ circlearrowleft ↺ looparrowright ↬
looparrowleft ↫ Lsh ↰ Rsh ↱ multimap ⊸ nrightarrow ↛ nleftarrow ↚ nleftrightarrow ↮ nRightarrow ⇏
nLeftarrow ⇍ nLeftrightarrow ⇎
++sum ∑ +prod ∏ coprod ∐ ++int ∫ +iint ∬ iiint ∭ iiiint ⨌ idotsint ∫⋯∫ +oint ∮ oiint ∯ bigcap ⋂ +bigcup ⋃
bigsqcup ⨆ bigvee ⋁ bigwedge ⋀ bigoplus ⨁ bigotimes ⨂ bigodot ⨀ biguplus ⨄
+infty ∞ +partial ∂ +nabla ∇ +forall ∀ +exists ∃ nexists ∄ +emptyset ∅ varnothing ∅ neg ¬ lnot ¬ top ⊤
bot ⊥ angle ∠ measuredangle ∡ sphericalangle ∢ triangle △ triangledown ▽ blacktriangle ▲
blacktriangledown ▼ square □ Box □ blacksquare ■ Diamond ◇ lozenge ◊ blacklozenge ⧫ bigstar ★ hbar ℏ
hslash ℏ ell ℓ wp ℘ Re ℜ Im ℑ imath ı jmath ȷ eth ð mho ℧ Finv Ⅎ Game ⅁ Bbbk 𝕜 complement ∁ prime ′
backprime ‵ surd √ flat ♭ natural ♮ sharp ♯ clubsuit ♣ diamondsuit ♢ heartsuit ♡ spadesuit ♠
circledR ® circledS Ⓢ checkmark ✓ maltese ✠ diagup ╱ diagdown ╲
+ldots … +cdots ⋯ vdots ⋮ ddots ⋱ +dots … dotsc … dotsb ⋯ dotsm ⋯ dotsi ⋯ colon :
langle ⟨ rangle ⟩ lceil ⌈ rceil ⌉ lfloor ⌊ rfloor ⌋ lbrace { rbrace } lbrack [ rbrack ] lvert | rvert |
lVert ‖ rVert ‖ vert | Vert ‖ ulcorner ⌜ urcorner ⌝ llcorner ⌞ lrcorner ⌟ lgroup ⟮ rgroup ⟯
lmoustache ⎰ rmoustache ⎱ backslash \
+sin sin +cos cos +tan tan cot cot sec sec csc csc arcsin arcsin arccos arccos arctan arctan sinh sinh
cosh cosh tanh tanh coth coth +log log +ln ln lg lg +exp exp +lim lim limsup lim␣sup liminf lim␣inf
varlimsup lim̅ varliminf lim̲ injlim inj␣lim projlim proj␣lim +max max +min min sup sup inf inf arg arg
+det det dim dim ker ker deg deg gcd gcd hom hom Pr Pr bmod mod mod mod
textbackslash \ textasciitilde ~ textasciicircum ^ textunderscore _ textbar | textless < textgreater >
textendash – textemdash — textbullet • textellipsis … textdegree ° textquoteleft ‘ textquoteright ’
textquotedblleft “ textquotedblright ” textregistered ® texttrademark ™ textcopyright © copyright ©
pounds £ euro € texteuro € textohm Ω textmu µ textpm ± texttimes × textdagger † S § P ¶ slash / ss ß ae æ
AE Æ oe œ OE Œ aa å AA Å o ø O Ø l ł L Ł i ı j ȷ LaTeX LaTeX TeX TeX LaTeXe LaTeX2ε XeLaTeX XeLaTeX
qed ∎ degree °
`;

/** Commands that are not letters only, and pairs: [label, inserted text, detail]. */
const PAIRS = [
  ['\\left( \\right)', '\\left( ${} \\right)${}', '( … )'],
  ['\\left[ \\right]', '\\left[ ${} \\right]${}', '[ … ]'],
  ['\\left\\{ \\right\\}', '\\left\\\\{ ${} \\right\\\\}${}', '{ … }'],
  ['\\left| \\right|', '\\left| ${} \\right|${}', '| … |'],
  ['\\left\\| \\right\\|', '\\left\\| ${} \\right\\|${}', '‖ … ‖'],
  ['\\left\\langle \\right\\rangle', '\\left\\langle ${} \\right\\rangle${}', '⟨ … ⟩'],
  ['\\left\\lfloor \\right\\rfloor', '\\left\\lfloor ${} \\right\\rfloor${}', '⌊ … ⌋'],
  ['\\left\\lceil \\right\\rceil', '\\left\\lceil ${} \\right\\rceil${}', '⌈ … ⌉'],
  ['\\left. \\right|', '\\left. ${} \\right|_{${}}${}', 'evaluated at'],
  ['\\( \\)', '\\( ${} \\)${}', 'math in the line'],
  ['\\[ \\]', '\\[\n\t${}\n\\]', 'displayed math'],
  ['\\,', null, 'thin space'],
  ['\\:', null, 'medium space'],
  ['\\;', null, 'thick space'],
  ['\\!', null, 'negative thin space'],
  ['\\\\', null, 'line break'],
  ['\\%', null, '%'],
  ['\\&', null, '&'],
  ['\\$', null, '$'],
  ['\\#', null, '#'],
  ['\\_', null, '_'],
  ['\\{', null, '{'],
  ['\\}', null, '}'],
  ['\\|', null, '‖'],
  ['\\-', null, 'hyphenation point'],
];

const FIGURE = '\t\\centering\n\t\\includegraphics[width=${0.8}\\linewidth]{${}}\n\t\\caption{${}}\n\t\\label{fig:${}}';
const TABULAR =
  '\\begin{tabular}{${lcc}}\n\t\t\\toprule\n\t\t${Column 1} & ${Column 2} & ${Column 3} \\\\\n\t\t\\midrule\n\t\t${} & ${} & ${} \\\\\n\t\t\\bottomrule\n\t\\end{tabular}';
const TABLE = `\t\\centering\n\t\\caption{\${}}\n\t\\label{tab:\${}}\n\t${TABULAR}`;
const ITEM = '\t\\item ${}';
const FRAME = '\t\\frametitle{${}}\n\t${}';
const ROW = '\t${} & ${} \\\\\n\t${} & ${}';
const ALIGNED = '\t${} &= ${} \\\\\n\t${} &= ${}';

/** [name, detail, arguments, body, boost]; the body is one empty line when there is none. */
export const ENVIRONMENTS = [
  ['document', 'text of the document', '', '\n${}\n', 20],
  ['abstract', 'summary'],
  ['figure', 'picture with a caption', '[${htbp}]', FIGURE, 50],
  ['figure*', 'picture over both columns', '[${tbp}]', FIGURE],
  ['subfigure', 'part of a figure (subcaption)', '{${0.48}\\linewidth}', '\t\\centering\n\t\\includegraphics[width=\\linewidth]{${}}\n\t\\caption{${}}\n\t\\label{fig:${}}'],
  ['wrapfigure', 'picture with text around (wrapfig)', '{${r}}{${0.4}\\linewidth}', '\t\\centering\n\t\\includegraphics[width=\\linewidth]{${}}\n\t\\caption{${}}\n\t\\label{fig:${}}'],
  ['SCfigure', 'caption beside the picture (sidecap)', '', FIGURE],
  ['table', 'table with a caption', '[${htbp}]', TABLE, 50],
  ['table*', 'table over both columns', '[${tbp}]', TABLE],
  ['subtable', 'part of a table (subcaption)', '{${0.48}\\linewidth}', '\t\\centering\n\t\\caption{${}}\n\t${}'],
  ['sidewaystable', 'turned table (rotating)', '', TABLE],
  ['threeparttable', 'table with notes (threeparttable)'],
  ['tablenotes', 'notes of a table (threeparttable)', '', ITEM],
  ['tabular', 'rows and columns', '{${lcc}}', '\t${} & ${} & ${} \\\\', 40],
  ['tabular*', 'table of a width', '{${\\linewidth}}{${lcc}}', '\t${} & ${} & ${} \\\\'],
  ['tabularx', 'columns that fill the width (tabularx)', '{${\\linewidth}}{${lXX}}', '\t${} & ${} & ${} \\\\'],
  ['tabulary', 'balanced columns (tabulary)', '{${\\linewidth}}{${LLL}}', '\t${} & ${} & ${} \\\\'],
  ['tblr', 'table (tabularray)', '{${lcc}}', '\t${} & ${} & ${} \\\\'],
  ['longtable', 'table over pages (longtable)', '{${lcc}}', '\t\\caption{${}} \\\\\n\t\\toprule\n\t${} & ${} & ${} \\\\\n\t\\midrule\n\t\\endhead\n\t${}\n\t\\bottomrule'],
  ['landscape', 'turned page (pdflscape)'],
  ['itemize', 'bullet list', '', ITEM, 50],
  ['enumerate', 'numbered list', '', ITEM, 50],
  ['description', 'list of terms', '', '\t\\item[${}] ${}', 20],
  ['quote', 'short quotation', '', undefined, 10],
  ['quotation', 'long quotation'],
  ['displayquote', 'quotation (csquotes)'],
  ['verse', 'poem'],
  ['center', 'centred text', '', undefined, 20],
  ['flushleft', 'text at the left'],
  ['flushright', 'text at the right'],
  ['minipage', 'column of a width', '[${t}]{${0.48}\\linewidth}'],
  ['multicols', 'several columns (multicol)', '{${n}}'],
  ['spacing', 'line spacing (setspace)', '{${1.5}}'],
  ['titlepage', 'title page'],
  ['appendices', 'appendices (appendix)'],
  ['thebibliography', 'list of references', '{${widest}}', '\t\\bibitem{${}} ${}'],
  ['verbatim', 'text as typed', '', '${}'],
  ['verbatim*', 'text as typed, spaces shown', '', '${}'],
  ['Verbatim', 'text as typed (fancyvrb)', '', '${}'],
  ['lstlisting', 'code (listings)', '[language=${Python}]', '${}', 20],
  ['minted', 'code (minted)', '{${python}}', '${}', 10],
  ['comment', 'left out (comment)', '', '${}'],
  ['filecontents', 'writes a file', '{${}}', '${}'],
  ['equation', 'numbered equation', '', '\t${}', 50],
  ['equation*', 'equation without a number (amsmath)', '', '\t${}', 20],
  ['align', 'aligned equations (amsmath)', '', ALIGNED, 50],
  ['align*', 'aligned, no numbers (amsmath)', '', ALIGNED, 20],
  ['alignat', 'aligned, own spacing (amsmath)', '{${n}}', ALIGNED],
  ['alignat*', 'aligned, own spacing, no numbers (amsmath)', '{${n}}', ALIGNED],
  ['flalign', 'aligned over the full width (amsmath)', '', ALIGNED],
  ['flalign*', 'aligned over the full width, no numbers (amsmath)', '', ALIGNED],
  ['gather', 'centred equations (amsmath)', '', '\t${} \\\\\n\t${}'],
  ['gather*', 'centred equations, no numbers (amsmath)', '', '\t${} \\\\\n\t${}'],
  ['multline', 'equation over lines (amsmath)', '', '\t${} \\\\\n\t${}'],
  ['multline*', 'equation over lines, no number (amsmath)', '', '\t${} \\\\\n\t${}'],
  ['split', 'aligned parts of an equation (amsmath)', '', ALIGNED],
  ['aligned', 'aligned block in math (amsmath)', '', ALIGNED],
  ['alignedat', 'aligned block, own spacing (amsmath)', '{${n}}', ALIGNED],
  ['gathered', 'centred block in math (amsmath)', '', '\t${} \\\\\n\t${}'],
  ['subequations', 'equations 1a, 1b (amsmath)'],
  ['eqnarray', 'aligned equations (old)', '', '\t${} &=& ${}'],
  ['math', 'math in the line'],
  ['displaymath', 'displayed math'],
  ['cases', 'cases with a brace (amsmath)', '', '\t${} & \\text{if } ${} \\\\\n\t${} & \\text{otherwise}', 20],
  ['dcases', 'large cases (mathtools)', '', '\t${} & \\text{if } ${} \\\\\n\t${} & \\text{otherwise}'],
  ['matrix', 'matrix (amsmath)', '', ROW],
  ['pmatrix', 'matrix ( ) (amsmath)', '', ROW, 20],
  ['bmatrix', 'matrix [ ] (amsmath)', '', ROW, 20],
  ['Bmatrix', 'matrix { } (amsmath)', '', ROW],
  ['vmatrix', 'determinant | | (amsmath)', '', ROW],
  ['Vmatrix', 'matrix ‖ ‖ (amsmath)', '', ROW],
  ['smallmatrix', 'matrix in the line (amsmath)', '', ROW],
  ['array', 'rows and columns in math', '{${cc}}', ROW],
  ['theorem', 'theorem'],
  ['lemma', 'lemma'],
  ['corollary', 'corollary'],
  ['proposition', 'proposition'],
  ['definition', 'definition'],
  ['example', 'example'],
  ['remark', 'remark'],
  ['proof', 'proof (amsthm)', '', undefined, 10],
  ['algorithm', 'algorithm with a caption (algorithm)', '[${htbp}]', '\t\\caption{${}}\n\t\\label{alg:${}}\n\t\\begin{algorithmic}[1]\n\t\t\\State ${}\n\t\\end{algorithmic}'],
  ['algorithmic', 'steps (algpseudocode)', '[${n}]', '\t\\State ${}'],
  ['frame', 'slide (beamer)', '', FRAME, 10],
  ['block', 'block with a title (beamer)', '{${}}'],
  ['alertblock', 'highlighted block (beamer)', '{${}}'],
  ['exampleblock', 'example block (beamer)', '{${}}'],
  ['columns', 'columns (beamer)', '', '\t\\begin{column}{0.5\\textwidth}\n\t\t${}\n\t\\end{column}\n\t\\begin{column}{0.5\\textwidth}\n\t\t${}\n\t\\end{column}'],
  ['column', 'one column (beamer)', '{${0.5}\\textwidth}'],
  ['tikzpicture', 'drawing (TikZ)', '', '\t\\draw ${(0,0)} -- ${(1,1)};', 10],
  ['axis', 'plot (pgfplots)', '[xlabel=${x}, ylabel=${y}]', '\t\\addplot ${};'],
  ['scope', 'part of a drawing (TikZ)', '[${}]'],
  ['tcolorbox', 'coloured box (tcolorbox)', '[title=${}]'],
  ['mdframed', 'framed text (mdframed)'],
  ['letter', 'letter', '{${}}'],
];

const DOCUMENT =
  '\\documentclass[${11pt}]{${article}}\n\\usepackage{amsmath}\n\\usepackage{graphicx}\n\\usepackage{hyperref}\n\n\\title{${Title}}\n\\author{${Author}}\n\\date{\\today}\n\n\\begin{document}\n\\maketitle\n\n${}\n\n\\end{document}';

/** The `/` menu: [label, detail, words that find it, inserted text or `env:<name>`]. */
export const INSERT_MENU = [
  ['Section', '\\section', 'heading title h1', '\\section{${}}${}'],
  ['Subsection', '\\subsection', 'heading title h2', '\\subsection{${}}${}'],
  ['Subsubsection', '\\subsubsection', 'heading title h3', '\\subsubsection{${}}${}'],
  ['Paragraph', '\\paragraph', 'heading title h4', '\\paragraph{${}}${}'],
  ['Chapter', '\\chapter', 'heading title book report', '\\chapter{${}}${}'],
  ['Figure', 'figure', 'picture image photo includegraphics', 'env:figure'],
  ['Two Figures', 'subfigure', 'picture image subfigure side by side', '\\begin{figure}[${htbp}]\n\t\\centering\n\t\\begin{subfigure}{0.48\\linewidth}\n\t\t\\includegraphics[width=\\linewidth]{${}}\n\t\t\\caption{${}}\n\t\\end{subfigure}\\hfill\n\t\\begin{subfigure}{0.48\\linewidth}\n\t\t\\includegraphics[width=\\linewidth]{${}}\n\t\t\\caption{${}}\n\t\\end{subfigure}\n\t\\caption{${}}\n\t\\label{fig:${}}\n\\end{figure}'],
  ['Table', 'table', 'tabular grid booktabs rows columns', 'env:table'],
  ['Equation', 'equation', 'math formula numbered', 'env:equation'],
  ['Aligned Equations', 'align', 'align math formula', 'env:align'],
  ['Inline Math', '$ … $', 'math formula', '$${}$${}'],
  ['Display Math', '\\[ … \\]', 'math formula block unnumbered', '\\[\n\t${}\n\\]'],
  ['Bulleted List', 'itemize', 'itemize bullet unordered ul', 'env:itemize'],
  ['Numbered List', 'enumerate', 'enumerate ordered ol', 'env:enumerate'],
  ['Description List', 'description', 'terms definitions', 'env:description'],
  ['Matrix', 'pmatrix', 'math pmatrix bmatrix array', 'env:pmatrix'],
  ['Cases', 'cases', 'math piecewise function', 'env:cases'],
  ['Fraction', '\\frac', 'math divide', '\\frac{${}}{${}}${}'],
  ['Citation', '\\cite', 'cite reference bibliography source', '\\cite{${}}${}'],
  ['Reference', '\\ref', 'ref label cross number', '\\ref{${}}${}'],
  ['Label', '\\label', 'anchor name', '\\label{${}}${}'],
  ['Link', '\\href', 'href url web hyperlink address', '\\href{${}}{${}}${}'],
  ['Footnote', '\\footnote', 'note', '\\footnote{${}}${}'],
  ['Code Block', 'lstlisting', 'listing source program minted', 'env:lstlisting'],
  ['Verbatim', 'verbatim', 'code plain text', 'env:verbatim'],
  ['Quote', 'quote', 'quotation cite', 'env:quote'],
  ['Theorem', 'theorem', 'lemma math', 'env:theorem'],
  ['Proof', 'proof', 'math theorem', 'env:proof'],
  ['Algorithm', 'algorithm', 'pseudocode code steps', 'env:algorithm'],
  ['Drawing', 'tikzpicture', 'tikz diagram graphic', 'env:tikzpicture'],
  ['Columns', 'multicols', 'multicol two', 'env:multicols'],
  ['Centered Text', 'center', 'centre align', 'env:center'],
  ['Slide', 'frame', 'beamer frame presentation', 'env:frame'],
  ['Abstract', 'abstract', 'summary', 'env:abstract'],
  ['Bold', '\\textbf', 'strong format', '\\textbf{${}}${}'],
  ['Italic', '\\textit', 'emphasis format', '\\textit{${}}${}'],
  ['Table of Contents', '\\tableofcontents', 'toc outline', '\\tableofcontents\n'],
  ['Bibliography', 'thebibliography', 'references sources', 'env:thebibliography'],
  ['Page Break', '\\newpage', 'new page', '\\newpage\n'],
  ['Package', '\\usepackage', 'preamble import', '\\usepackage{${}}${}'],
  ['New Command', '\\newcommand', 'macro define preamble', '\\newcommand{\\${name}}{${}}${}'],
  ['Document', '\\documentclass', 'article template new preamble', DOCUMENT],
];

const PACKAGES = `
++amsmath math environments|+amssymb math symbols|+amsthm theorems|mathtools more of amsmath|bm bold math
|physics physics notation|cancel strike out in math|siunitx numbers and units|mhchem chemistry
|++graphicx pictures|+xcolor colours|+hyperref links|url web addresses|cleveref references with their kind
|varioref references with the page|+geometry page margins|fancyhdr header and footer|setspace line spacing
|parskip space between paragraphs|titlesec heading styles|tocloft style of the contents|multicol columns
|+booktabs table rules|multirow cells over rows|array column types|tabularx columns that fill the width
|longtable tables over pages|tabularray tables|makecell cells with line breaks|colortbl colours in tables
|threeparttable notes of tables|float place floats here [H]|caption style of captions
|subcaption parts of figures|wrapfig text around pictures|placeins keep floats in place|rotating turned floats
|pdflscape turned pages|enumitem lists|listings code|minted highlighted code|fancyvrb text as typed
|verbatim text as typed|algorithm algorithms|algpseudocode steps of algorithms|algorithm2e algorithms
|natbib citations|biblatex references|csquotes quotation marks|babel languages|polyglossia languages (XeTeX)
|inputenc input encoding|fontenc font encoding|fontspec fonts (XeTeX, LuaTeX)|unicode-math math fonts
|lmodern Latin Modern font|microtype better spacing|newtxtext Times text|newtxmath Times math
|mathrsfs script letters|dsfont double-struck letters|tikz drawings|pgfplots plots
|circuitikz circuits|tcolorbox coloured boxes|mdframed framed text|soul highlight|ulem underline
|todonotes notes to do|comment leave text out|lipsum filler text|blindtext filler text|appendix appendices
|glossaries glossary and acronyms|makeidx index|imakeidx index|etoolbox tools for macros|xparse argument lists
|xspace space after macros|ifthen conditions|calc calculations|pdfpages pages of PDFs|svg SVG pictures
|standalone parts compiled alone|subfiles parts compiled alone|import files in folders|lineno line numbers
|textcomp text symbols|gensymb degree and more|eurosym euro sign|authblk authors and institutes
|marginnote notes in the margin|changepage change margins|adjustbox fit boxes|datetime2 dates`;

const CLASSES = `
++article short document|+report document with chapters|+book book|letter letter|+beamer slides|minimal bare minimum
|standalone one picture or part|memoir books|scrartcl KOMA article|scrreprt KOMA report|scrbook KOMA book
|scrlttr2 KOMA letter|amsart AMS article|amsbook AMS book|IEEEtran IEEE papers|acmart ACM papers
|elsarticle Elsevier papers|llncs Springer LNCS|revtex4-2 APS papers|exam exams|moderncv curriculum vitae
|tufte-handout Tufte handout|a0poster posters|tikzposter posters`;

const COLORS =
  'black|blue|brown|cyan|darkgray|gray|green|lightgray|lime|magenta|olive|orange|pink|purple|red|teal|violet|white|yellow';

const BIB_STYLES =
  'plain|unsrt|alpha|abbrv|plainnat|unsrtnat|abbrvnat|apalike|IEEEtran|ieeetr|acm|siam|apsrev4-2|elsarticle-num|splncs04';

const boostOf = (plus) => [0, 20, 50][plus.length];

function parseList(text) {
  return text.split('|').map((entry) => {
    const [, plus, label, detail] = /^(\+*)(\S+)\s*(.*)$/.exec(entry.trim());
    return { label, detail, boost: boostOf(plus), type: 'namespace' };
  });
}

/** Fixed values of an argument, by command. */
export const ARGUMENTS = {
  usepackage: parseList(PACKAGES),
  documentclass: parseList(CLASSES),
  bibliographystyle: parseList(BIB_STYLES),
  color: parseList(COLORS),
  pagestyle: parseList('plain page number only|empty nothing|headings running heads|fancy fancyhdr'),
  pagenumbering: parseList('arabic 1, 2, 3|roman i, ii, iii|Roman I, II, III|alph a, b, c|Alph A, B, C'),
  theoremstyle: parseList('plain italic text|definition upright text|remark upright, light heading'),
};

/** `name{a}[b]` → `\name{${1:a}}[${2:b}]${3}`: Tab goes through the places and then behind them. */
function templateOf(signature) {
  let n = 0;
  const body = signature
    .replace(/␣/g, ' ')
    .replace(/([{[<])([^{}[\]<>]*)([}\]>])|\|\|/g, (all, open, text, close) => {
      n++;
      if (!open) return `|\${${n}}|`;
      return `${open}\${${n}${text ? `:${text}` : ''}}${close}`;
    });
  return n ? `\\${body}\${${n + 1}}` : null;
}

function parseCommands() {
  const out = [];
  for (const line of COMMANDS.trim().split('\n')) {
    const [, plus, signature, detail] = /^(\+*)(\S+) (.*)$/.exec(line);
    const name = /^[A-Za-z@]+\*?/.exec(signature)[0];
    const template = templateOf(signature);
    out.push({
      label: `\\${name}`,
      detail: template && signature !== name ? `${signature.slice(name.length).replace(/␣/g, '')} ${detail}`.trim() : detail,
      type: 'function',
      boost: boostOf(plus),
      template,
      text: template ? null : `\\${signature.replace(/␣/g, ' ')}`,
    });
  }
  const words = SYMBOLS.trim().split(/\s+/);
  for (let i = 0; i < words.length; i += 2) {
    const [, plus, name] = /^(\+*)(.*)$/.exec(words[i]);
    out.push({
      label: `\\${name}`,
      detail: words[i + 1].replace(/␣/g, ' '),
      type: 'constant',
      boost: boostOf(plus),
      template: null,
      text: `\\${name}`,
    });
  }
  for (const [label, template, detail] of PAIRS) {
    out.push({ label, detail, type: 'function', boost: template ? 0 : -90, template, text: template ? null : label });
  }
  return out;
}

export const LATEX_COMMANDS = parseCommands();
