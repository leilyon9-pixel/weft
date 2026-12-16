const fs=require('node:fs'),http=require('node:http'),uuid=require('node:crypto').randomUUID
const [, ,name='demo',port='4178']=process.argv
if(!/^[a-zA-Z0-9_-]+$/.test(name))throw Error('invalid name')
const file=__dirname+'/'+name+'.json',host='127.0.0.1:'+port
function read(){
 const d=JSON.parse(fs.readFileSync(file,'utf8').replace(/^\uFEFF/,''))
 const log=fs.existsSync(file+'l')?fs.readFileSync(file+'l','utf8').trim().split('\n').filter(Boolean).map(x=>JSON.parse(x)):[]
 for(const m of log){
 let i=d.items.find(i=>i.id===m.id)
 if(!i)d.items.push(i={id:m.id,title:m.title,text:''})
 ;(i.messages??=[]).push(m)
 }
 return {...d,name}
}
read()
http.createServer(async(q,r)=>{
 r.setHeader('Cache-Control','no-store')
 try{
 if(q.headers.host!==host)throw Error()
 if(q.method==='GET'&&q.url==='/'){r.setHeader('Content-Type','text/html; charset=utf-8');return r.end(fs.readFileSync(__dirname+'/index.html'))}
 if(q.url!='/data')throw Error()
 r.setHeader('Content-Type','application/json')
 if(q.method==='GET')return r.end(JSON.stringify(read()))
 if(q.method!=='POST'||q.headers.origin!=='http://'+host||q.headers['content-type']!=='application/json')throw Error()
 let s='';q.setEncoding('utf8');for await(const c of q){s+=c;if(s.length>1000000)throw Error()}
 const {board,rows}=JSON.parse(s),d=read()
 if(board!==name||!rows.length)throw Error()
 const lines=rows.map(({id,title,action,text})=>{
 if(!id&&title?.trim())id=Date.now()+Math.floor(Math.random()*100000)
 else {const i=d.items.find(i=>i.id===id);if(!i)throw Error();title=i.title}
 if(typeof text!=='string'||(!text.trim()&&!action))throw Error()
 return JSON.stringify({key:uuid(),id,title,action,text,time:new Date()})
 })
 fs.appendFileSync(file+'l',lines.join('\n')+'\n')
 r.end('{}')
 }catch{r.writeHead(400);r.end()}
}).listen(+port,'127.0.0.1',()=>console.log('http://'+host))
