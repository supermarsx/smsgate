"""Build the branch-Pages fallback from the five approved public Markdown pages. Requires pandoc."""
from html import escape
from pathlib import Path
import json,re,subprocess
from html.parser import HTMLParser
project=Path(__file__).resolve().parents[1]
docs=project/'docs'
root=docs/'field-guide'
root.mkdir(parents=True,exist_ok=True)
data={name:(docs/'public'/name).read_text(encoding='utf-8') for name in ('index.md','architecture.md','downloads.md','ios.md','support.md')}
nav={k.replace('.md','.html'):v.splitlines()[0].removeprefix('# ') for k,v in data.items()}
diagram="""<figure aria-label="Android companion connects to Syncserver; web and iOS dashboards connect to Syncserver"><div class="diagram"><span>Android companion</span><strong aria-hidden="true">→</strong><span>Syncserver</span><strong aria-hidden="true">→</strong><span>Web dashboard<br>iOS operator preview</span></div><figcaption>One service, three types of client.</figcaption></figure>"""
class Sections(HTMLParser):
 def __init__(self):super().__init__();self.entries=[];self.inh=False
 def handle_starttag(self,k,a):
  if k in ('h1','h2'):
   self.entries.append([dict(a).get('id',''),'','']);self.inh=True
 def handle_endtag(self,k):
  if k in ('h1','h2'):self.inh=False
 def handle_data(self,d):
  if self.entries:
   i=1 if self.inh else 2
   self.entries[-1][i]+=d+' '
idx=[]
for source,markdown in data.items():
 page=source.replace('.md','.html')
 md=re.sub(r'\]\(([-a-z.]+)\.md\)',r'](\1.html)',markdown)
 md=md.replace('Search looks inside pages as you type; on mobile, open the magnifying glass in the header.','Search looks inside pages as you type. On a phone, the navigation panel is above the article.')
 md=re.sub(r'```mermaid\n.*?\n```','SMSGATE_APPROVED_DIAGRAM',md,flags=re.S)
 content=subprocess.check_output(['pandoc','-f','gfm','-t','html'],input=md,text=True).replace('<p>SMSGATE_APPROVED_DIAGRAM</p>',diagram)
 assert not re.search(r'<script|javascript:|<iframe',content,re.I)
 parser=Sections();parser.feed(content)
 idx.extend([title.strip(),page+('#'+ref if ref else ''),body.strip()] for ref,title,body in parser.entries)
 links=''.join(f'<a href="{href}"'+(' aria-current="page"' if href==page else '')+f'>{escape(title)}</a>' for href,title in nav.items())
 (root/page).write_text(f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{escape(nav[page])} · SMSGate</title><link rel="stylesheet" href="style.css"><script defer src="search.js"></script></head>
<body><a class="skip" href="#content">Skip to content</a><header><a href="index.html">SMSGate · Field guide</a></header><main><aside><label for="search">Search the guide</label><input id="search" type="search" autocomplete="off"><p role="status" id="status"></p><ul id="results"></ul><nav aria-label="Guide pages">{links}</nav></aside><article id="content">{content}<footer><a href="https://github.com/supermarsx/smsgate">Project repository</a></footer></article></main></body></html>
""",encoding='utf-8')
script=r'''(() => {"use strict";
const q=document.querySelector('#search'), out=document.querySelector('#results'), status=document.querySelector('#status');
function search(){
  out.replaceChildren();
  const terms=q.value.toLowerCase().trim().split(/\s+/).filter(Boolean);
  if(!terms.length){status.textContent='';return;}
  const rows=index.filter(([name,url,body])=>terms.every(t=>(name+' '+body).toLowerCase().includes(t)));
  status.textContent=rows.length?rows.length+' matching sections':'No matching sections';
  for(const [name,url] of rows){
    const li=document.createElement('li'), a=document.createElement('a');
    a.textContent=name; a.href=url; li.append(a); out.append(li);
  }
}
q.addEventListener('input',search);
q.addEventListener('keydown',e=>{
  if(e.key==='Escape'){q.value='';search();}
  if(e.key==='ArrowDown'&&out.firstElementChild){e.preventDefault();out.firstElementChild.firstElementChild.focus();}
});
})();'''
script=script.replace('"use strict";','"use strict";\nconst index = '+json.dumps(idx,ensure_ascii=True)+';',1)
(root/'search.js').write_text(script+'\n')
(docs/'index.html').write_text("""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>SMSGate documentation</title><link rel="canonical" href="./field-guide/"><meta http-equiv="refresh" content="0; url=./field-guide/"><main><h1>SMSGate documentation</h1><p><a href="./field-guide/">Open the searchable field guide</a></p></main></html>
""")
