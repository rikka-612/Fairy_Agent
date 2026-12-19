// Use explicit UnitValue units. Do not change a user's ruler or type preferences.
function(d,h){
    var need=h.need,one=h.one,can=h.method;
    var caps={text:can(d.artLayers,"add"),groups:can(d.layerSets,"add"),
        canvas:can(d,"resizeCanvas"),resize:can(d,"resizeImage"),
        png:typeof PNGSaveOptions!=="undefined"&&can(d,"saveAs")};
    function px(n){return new UnitValue(n,"px");}
    function val(n){return n.as("px");}
    function colour(s){
        var c=new SolidColor(),a=h.rgb(s);
        c.rgb.red=a[0];c.rgb.green=a[1];c.rgb.blue=a[2];return c;
    }
    function walk(node,out,level){
        need(level<20,"groups too deep");
        for(var j=0;j<node.layers.length;j++){
            var it=node.layers[j];out.push(it);
            need(out.length<=1000,"too many layers");
            if(it.typename==="LayerSet")walk(it,out,level+1);
        }
        return out;
    }
    function summary(verify){
        var layers=walk(d,[],0),a=[],i,it,x,b,txt;
        for(i=0;i<Math.min(layers.length,verify?1000:64);i++){
            it=layers[i];x=[it.name,it.typename==="LayerSet"?"group":String(it.kind),it.visible,it.opacity,it.allLocked,it.parent===d?"":it.parent.name];
            b=it.bounds;x.push([val(b[0]),val(b[1]),val(b[2]),val(b[3])]);
            if(it.typename==="ArtLayer"&&it.kind===LayerKind.TEXT){
                txt=it.textItem;
                x.push([verify?txt.contents:txt.contents.slice(0,100),h.attempt(function(){return txt.font;},null),
                    h.attempt(function(){return txt.size.as("pt");},null),h.attempt(function(){return txt.color.rgb.hexValue;},null)]);
            }
            if(h.live&&!verify&&it===d.activeLayer)x.push("selected");
            a.push(x);
        }
        return {pixels:[val(d.width),val(d.height)],dpi:d.resolution,mode:String(d.mode),count:layers.length,layers:a};
    }
    function get(n){
        var it=one(walk(d,[],0),n);
        for(var v=it;v&&v.typename!=="Document";v=v.parent)need(!v.allLocked,"locked layer");
        return it;
    }
    function free(n){need(!one(walk(d,[],0),n,true),"duplicate layer: "+n);}
    function paint(it,o){
        if(o.text!==undefined||o.size||o.font||o.fill){
            need(it.typename==="ArtLayer"&&it.kind===LayerKind.TEXT,"expected a text layer");
            var t=it.textItem;
            if(o.text!==undefined)t.contents=o.text.replace(/\r?\n/g,"\r");
            if(o.size)t.size=new UnitValue(o.size,"pt");
            if(o.fill)t.color=colour(o.fill);
            if(o.font){t.font=o.font;need(t.font===o.font,"missing font");}
        }
    }
    function apply(o){
        var it,parent=d,j,unit;
        if(o.layer){
            parent=get(o.layer);need(parent.typename==="LayerSet","not a layer group");
        }
        if(o.w)need(o.w*o.h<=16000000,"pixel limit");
        switch(o.op){
        case "layer":
            free(o.name);it=parent.artLayers.add();it.name=o.name;break;
        case "select":
            d.activeLayer=get(o.name);return;
        case "delete":
            it=get(o.name);
            need(!it.isBackgroundLayer&&it.typename==="ArtLayer","only ordinary layers can be deleted");
            need(it.parent!==d||d.layers.length>1,"last layer");
            it.remove();return;
        case "crop":
            need(o.x>=0&&o.y>=0&&o.x+o.w<=val(d.width)&&o.y+o.h<=val(d.height),"crop outside canvas");
            d.crop([px(o.x),px(o.y),px(o.x+o.w),px(o.y+o.h)]);return;
        case "flip_horizontal":case "flip_vertical":
            it=get(o.name);
            it.resize(o.op==="flip_horizontal"?-100:100,o.op==="flip_vertical"?-100:100,AnchorPosition.MIDDLECENTER);return;
        case "rotate_canvas":
            need(o.rotate===90||o.rotate===-90||o.rotate===180,"expected 90, -90 or 180 degrees");
            d.rotateCanvas(o.rotate);return;
        case "move_above":case "move_below":
            it=get(o.name);var ref=get(o.source);
            need(it!==ref&&it.parent===ref.parent&&!it.isBackgroundLayer,"expected different sibling layers");
            need(o.op!=="move_below"||!ref.isBackgroundLayer,"cannot move below background");
            it.move(ref,o.op==="move_above"?ElementPlacement.PLACEBEFORE:ElementPlacement.PLACEAFTER);return;
        case "gaussian_blur":case "desaturate":case "invert":case "brightness_contrast":case "sharpen":
            it=get(o.name);
            need(it.typename==="ArtLayer"&&it.kind===LayerKind.NORMAL,"expected a pixel layer");
            need(!h.attempt(function(){return d.selection.bounds;},null),"clear selection first");
            d.activeLayer=it;
            if(o.op==="gaussian_blur")it.applyGaussianBlur(o.radius);
            else if(o.op==="desaturate")it.desaturate();
            else if(o.op==="sharpen")it.applySharpen();
            else if(o.op==="brightness_contrast")it.adjustBrightnessContrast(o.brightness,o.contrast);
            else it.invert();
            return;
        case "canvas":
            need(caps.canvas,"canvas unavailable");
            d.resizeCanvas(px(o.w),px(o.h),AnchorPosition.MIDDLECENTER);return;
        case "resize":
            need(caps.resize,"image size unavailable");
            d.resizeImage(px(o.w),px(o.h),undefined,ResampleMethod.BICUBIC);return;
        case "group":
            free(o.name);need(caps.groups,"no groups");it=parent.layerSets.add();it.name=o.name;
            if(o.members)for(j=o.members.length-1;j>=0;j--)get(o.members[j]).move(it,ElementPlacement.INSIDE);
            break;
        case "text":
            free(o.name);need(caps.text,"no text");it=parent.artLayers.add();it.kind=LayerKind.TEXT;
            paint(it,o);it.textItem.position=[px(o.x),px(o.y)];it.name=o.name;break;
        case "rect":
            free(o.name);it=parent.artLayers.add();it.name=o.name;d.activeLayer=it;
            need(o.x>=0&&o.y>=0&&o.x+o.w<=val(d.width)&&o.y+o.h<=val(d.height),"rectangle outside canvas");
            d.selection.select([[px(o.x),px(o.y)],[px(o.x+o.w),px(o.y)],[px(o.x+o.w),px(o.y+o.h)],[px(o.x),px(o.y+o.h)]]);
            try{d.selection.fill(colour(o.fill));}finally{d.selection.deselect();}break;
        case "duplicate":
            free(o.name);it=get(o.source).duplicate();it.name=o.name;paint(it,o);break;
        case "edit":
            it=get(o.name);
            if(o.rename){free(o.rename);it.name=o.rename;}
            paint(it,o);break;
        default:need(false,"unknown operation");
        }
        if(o.layer&&(o.op==="duplicate"||o.op==="edit"))it.move(parent,ElementPlacement.INSIDE);
        if(o.scale)it.resize(o.scale,o.scale,AnchorPosition.MIDDLECENTER);
        if(o.rotate)it.rotate(o.rotate);
        if(o.dx||o.dy)it.translate(px(o.dx||0),px(o.dy||0));
        if(o.opacity!==undefined)it.opacity=o.opacity;
        if(o.visible!==undefined)it.visible=o.visible;
        if(o.blend)it.blendMode={normal:BlendMode.NORMAL,multiply:BlendMode.MULTIPLY,screen:BlendMode.SCREEN,overlay:BlendMode.OVERLAY}[o.blend];
    }
    function limit(){
        need(val(d.width)*val(d.height)<=16000000&&walk(d,[],0).length<=128,"complex document");
    }
    return {caps:caps,limit:limit,snapshot:function(){return summary(false);},verify:function(){return h.pack(summary(true));},apply:apply,
        png:function(path){
            need(caps.png,"PNG unavailable");
            d.saveAs(new File(path),new PNGSaveOptions(),true,Extension.LOWERCASE);
        }
    };
}
